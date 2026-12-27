//! 桌面端：托盘菜单、协同模式开关、面板，以及把核心库（ultralinking-core）接到界面上。
//! 发现、配对、加密连接、按排列交接键鼠、剪贴板都在核心库里；这里只负责转发命令和通知。

mod autostart;
pub mod cli;
pub mod firewall;
mod mcp;
pub mod mcp_setup;
mod i18n;

use std::sync::{Arc, Mutex};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, Wry,
};
use ultralinking_core::engine::{FrameOut, ViewInput};
use ultralinking_core::screen::Want;
use ultralinking_core::{DeviceView, FoundView, Handle, Notice, Status};

mod border;
mod ring;
mod transfer;

/// 布局按原样存取（JSON）。v2：{"version":2,"devices":[{"id","x","y","pose":null}],"links":{...},"rev":...}，
/// pose 留给 VR/AR 版放三维位置和朝向；rev 由核心库维护，用于多台电脑之间同步。
type Layout = serde_json::Value;

struct TrayItems {
    toggle: CheckMenuItem<Wry>,
    lock: CheckMenuItem<Wry>,
    autostart: CheckMenuItem<Wry>,
    open: MenuItem<Wry>,
    overview: MenuItem<Wry>,
    ai: MenuItem<Wry>,
    update: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

struct AppState {
    lang: Mutex<String>,
    items: Mutex<Option<TrayItems>>,
    engine: Mutex<Option<Handle>>,
    /// Windows 防火墙状态（后台查一次，查的时候要起 PowerShell，约 1 秒）
    firewall: Arc<Mutex<Option<firewall::State>>>,
    /// 被看、被操控时亮蓝色边框（默认关；关着时根本不建边框窗口）
    border: std::sync::atomic::AtomicBool,
}

/// 把 Windows 防火墙接进核心库的权限列表：别的电脑也能看到这台没放行，并请这台弹管理员确认
struct FirewallPerm(Arc<Mutex<Option<firewall::State>>>);

impl ultralinking_core::perms::Extra for FirewallPerm {
    fn list(&self) -> Vec<ultralinking_core::perms::PermState> {
        let state = match *self.0.lock().unwrap() {
            Some(firewall::State::Ok) => "ok",
            Some(firewall::State::Missing) => "missing",
            Some(firewall::State::Blocked) => "blocked",
            _ => return Vec::new(),
        };
        vec![ultralinking_core::perms::PermState { kind: "firewall".into(), state: state.into(), required: true }]
    }
    fn request(&self, kind: &str) {
        if kind == "firewall" {
            firewall::setup();
            *self.0.lock().unwrap() = Some(firewall::state());
        }
    }
}

fn engine(app: &AppHandle) -> Option<Handle> {
    app.state::<AppState>().engine.lock().unwrap().clone()
}

#[tauri::command]
fn list_devices(app: AppHandle) -> Vec<DeviceView> {
    engine(&app).map(|e| e.devices()).unwrap_or_default()
}

/// 附近还没配对的电脑
#[tauri::command]
fn found_devices(app: AppHandle) -> Vec<FoundView> {
    engine(&app).map(|e| e.found()).unwrap_or_default()
}

#[tauri::command]
fn engine_status(app: AppHandle) -> Option<Status> {
    engine(&app).map(|e| e.status())
}

#[tauri::command]
fn load_layout(app: AppHandle) -> Option<Layout> {
    engine(&app).and_then(|e| e.layout())
}

#[tauri::command]
fn save_layout(app: AppHandle, layout: Layout) -> Result<(), String> {
    engine(&app).ok_or("引擎没有启动")?.set_layout(layout);
    Ok(())
}

#[tauri::command]
fn get_collab_mode(app: AppHandle) -> bool {
    engine(&app).map(|e| e.status().collab).unwrap_or(false)
}

#[tauri::command]
fn set_collab_mode(app: AppHandle, on: bool) {
    apply_collab(&app, on);
}

/// 向附近的电脑发起配对：对方屏幕上会出现 6 位码，用户在这边输入
#[tauri::command]
fn pair_start(app: AppHandle, id: String) {
    if let Some(e) = engine(&app) {
        e.pair(&id);
    }
}

#[tauri::command]
fn pair_code(app: AppHandle, code: String) {
    if let Some(e) = engine(&app) {
        e.pair_code(&code);
    }
}

#[tauri::command]
fn pair_cancel(app: AppHandle) {
    if let Some(e) = engine(&app) {
        e.pair_cancel();
    }
}

/// 黑屏时重新点亮本机这块屏（降一档分辨率再升回）
#[tauri::command]
fn relink_display(app: AppHandle, id: String) {
    if let Some(e) = engine(&app) {
        e.relink_display(&id);
    }
}

/// 「刷新显示器」：所有电脑按现在的归属，把归自己的共享屏切过来、降分辨率再拉回
#[tauri::command]
fn refresh_monitors(app: AppHandle) {
    if let Some(e) = engine(&app) {
        e.refresh_monitors();
    }
}

/// 显示器遮罩：那块屏只在人眼里变黑，截图和远程画面照常。dev 可以是任何一台连着的电脑
#[tauri::command]
fn mask_display(app: AppHandle, dev: String, display: String, on: bool) {
    if let Some(e) = engine(&app) {
        e.mask(&dev, &display, on);
    }
}

/// 关掉所有电脑的遮罩（和按 Shift+Esc 一样）
#[tauri::command]
fn unmask_all(app: AppHandle) {
    if let Some(e) = engine(&app) {
        e.unmask_all();
    }
}

/// 接着但没启用的显示器：在本机启用（扩展到它们）
#[tauri::command]
fn enable_idle_monitors(app: AppHandle) {
    if let Some(e) = engine(&app) {
        e.enable_idle_monitors();
    }
}

#[tauri::command]
fn forget_device(app: AppHandle, id: String) {
    if let Some(e) = engine(&app) {
        e.forget(&id);
    }
}

/// 托盘里「锁住光标」那一项（快捷键作为菜单的加速键显示在右边）
fn tray_lock_text(l: &str) -> String {
    i18n::t(l, "trayLock")
}

/// 锁住 / 放开光标（None = 切换）
#[tauri::command]
fn set_lock(app: AppHandle, on: Option<bool>) {
    if let Some(e) = engine(&app) {
        e.set_lock(on);
    }
}

/// 地图总览：把键鼠直接交给这台电脑（不要求挨着）。Ctrl+Alt+Esc 回来
#[tauri::command]
fn take_control(app: AppHandle, id: String) {
    if let Some(e) = engine(&app) {
        e.take_control(&id);
    }
}

/// 第一次打开软件：一次性请求基础权限（Mac 辅助功能会弹系统授权框）
#[tauri::command]
fn request_permissions(app: AppHandle) {
    if let Some(e) = engine(&app) {
        e.request_permissions();
    }
}

/// 「被看或被操控时亮蓝框」开关：只属于这台电脑，存在本机（有这个文件 = 开），重启、升级都保留。默认关。
/// 不跟别的电脑同步（用户 2026-12-06：设置要本地保存）。
fn border_marker(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("border-on"))
}

pub(crate) fn border_on(app: &AppHandle) -> bool {
    app.state::<AppState>().border.load(std::sync::atomic::Ordering::Relaxed)
}

#[tauri::command]
fn get_border_pref(app: AppHandle) -> bool {
    border_on(&app)
}

#[tauri::command]
fn set_border_pref(app: AppHandle, on: bool) {
    apply_border(&app, on); // 只改本机
}

fn apply_border(app: &AppHandle, on: bool) {
    app.state::<AppState>().border.store(on, std::sync::atomic::Ordering::Relaxed);
    if let Some(m) = border_marker(app) {
        let _ = if on { std::fs::write(&m, b"1") } else { std::fs::remove_file(&m) };
    }
    let h = app.clone();
    let _ = app.run_on_main_thread(move || border::update(&h, None));
}

/// 本机版本和自更新状态（面板设置里显示）
#[tauri::command]
fn update_status(app: AppHandle) -> serde_json::Value {
    engine(&app).map(|e| serde_json::json!(e.update_status())).unwrap_or(serde_json::Value::Null)
}

/// 面板「更新」按钮：want = latest（GitHub 上的最新版）/ preview / 标签。下好马上重启安装，别的电脑会跟上
#[tauri::command]
fn update_now(app: AppHandle, want: String) -> serde_json::Value {
    let Some(e) = engine(&app) else { return serde_json::json!({ "ok": false, "error": "notRunning" }) };
    match e.update(ultralinking_core::update::Want::from_arg(&want)) {
        Ok(()) | Err("busy") => serde_json::json!({ "ok": true, "update": e.update_status() }),
        Err(err) => serde_json::json!({ "ok": false, "error": err, "update": e.update_status() }),
    }
}

/// 所有电脑共用的偏好（语言、边框）
#[tauri::command]
fn shared_prefs(app: AppHandle) -> serde_json::Value {
    engine(&app).map(|e| e.prefs()).unwrap_or_else(|| serde_json::json!({}))
}

/// 「玩游戏时也能从屏边切走」：只存本机，默认关
#[tauri::command]
fn get_game_edge(app: AppHandle) -> bool {
    engine(&app).is_some_and(|e| e.game_edge())
}

#[tauri::command]
fn set_game_edge(app: AppHandle, on: bool) {
    if let Some(e) = engine(&app) {
        e.set_game_edge(on);
    }
}

#[tauri::command]
fn set_shared_pref(app: AppHandle, key: String, value: serde_json::Value) {
    if let Some(e) = engine(&app) {
        e.set_pref(&key, value);
    }
}

/// 别的电脑改了共用偏好：本机跟着变（托盘语言、边框开关），再告诉面板
fn apply_shared_prefs(app: &AppHandle) {
    let Some(p) = engine(app).map(|e| e.prefs()) else { return };
    if let Some(l) = p.get("lang").and_then(|v| v.as_str()) {
        set_language(app.clone(), l.to_string());
    }
    let _ = app.emit("prefs-changed", p);
}

fn onboarded_marker(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("onboarded"))
}

/// 需不需要显示「开始使用」引导：第一次打开，或基础权限还没给
#[tauri::command]
fn needs_onboarding(app: AppHandle) -> bool {
    let first = onboarded_marker(&app).is_some_and(|p| !p.exists());
    let missing = engine(&app).is_some_and(|e| !e.status().permission);
    let fw = matches!(*app.state::<AppState>().firewall.lock().unwrap(), Some(firewall::State::Missing | firewall::State::Blocked));
    first || missing || fw
}

/// Windows：防火墙是否放行了本程序
#[tauri::command]
async fn firewall_status(app: AppHandle) -> firewall::State {
    let s = tauri::async_runtime::spawn_blocking(firewall::state).await.unwrap_or(firewall::State::Missing);
    *app.state::<AppState>().firewall.lock().unwrap() = Some(s);
    if let Some(e) = engine(&app) {
        e.refresh_perms();
    }
    s
}

/// 请某台电脑（可以是本机）弹出某项权限的授权：accessibility / screenRecording / firewall
#[tauri::command]
fn request_perm(app: AppHandle, dev: String, kind: String) {
    if let Some(e) = engine(&app) {
        e.request_perm(&dev, &kind);
    }
}

/// 面板打开时：马上重新查一次本机权限（协同关着时平时不轮询）
#[tauri::command]
fn refresh_perms(app: AppHandle) {
    if let Some(e) = engine(&app) {
        e.refresh_perms();
    }
}

/// Windows：请求一次管理员确认，放行本程序（同时清掉以前点「取消」留下的阻止规则）
#[tauri::command]
async fn fix_firewall(app: AppHandle) -> firewall::State {
    let _ = tauri::async_runtime::spawn_blocking(firewall::setup).await;
    firewall_status(app).await
}

/// 系统里卡着的鼠标键补一个松开（面板上「好像卡住了」提示里的按钮）
#[tauri::command]
async fn release_stuck_buttons(app: AppHandle) -> Vec<u8> {
    let Some(e) = engine(&app) else { return vec![] };
    e.release_stuck_buttons().await
}

/// 给 AI 助手的授权：每台电脑 off / view / control（面板「连接 AI 助手」里的「助手能做什么」）
#[tauri::command]
async fn agent_access(app: AppHandle) -> serde_json::Value {
    let Some(e) = engine(&app) else { return serde_json::Value::Null };
    e.agent(ultralinking_core::engine::AgentCmd::Access).await.unwrap_or_default()
}

/// 人在面板里改授权。id = 电脑 id 或 "all"；hours：0 = 一直有效
#[tauri::command]
async fn agent_allow(app: AppHandle, id: String, level: String, hours: Option<f64>) -> serde_json::Value {
    let Some(e) = engine(&app) else { return serde_json::Value::Null };
    let Some(level) = ultralinking_core::agent::Level::parse(&level) else { return serde_json::Value::Null };
    e.agent(ultralinking_core::engine::AgentCmd::Allow { dev: id, level, hours, by: "panel".into() }).await.unwrap_or_default()
}

#[tauri::command]
async fn agent_log(app: AppHandle, n: Option<usize>) -> serde_json::Value {
    let Some(e) = engine(&app) else { return serde_json::Value::Null };
    e.agent(ultralinking_core::engine::AgentCmd::Log { n: n.unwrap_or(20) }).await.unwrap_or_default()
}

/// 本机的 AI 助手和接入状态（面板「连接 AI 助手」）
#[tauri::command]
async fn ai_clients() -> serde_json::Value {
    tauri::async_runtime::spawn_blocking(mcp_setup::list).await.unwrap_or_default()
}

/// 把 UltraLinking 写进（或移出）这些助手的 MCP 配置
#[tauri::command]
async fn ai_connect(ids: Vec<String>, on: bool) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        mcp_setup::connect(&ids, on)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 开机自动运行：None = 这个版本不支持（开发版），否则是否已打开
#[tauri::command]
fn get_autostart() -> Option<bool> {
    autostart::installed().then(autostart::enabled)
}

#[tauri::command]
fn set_autostart(app: AppHandle, on: bool) -> Option<bool> {
    let _ = autostart::set(on);
    let now = autostart::enabled();
    if let Some(items) = app.state::<AppState>().items.lock().unwrap().as_ref() {
        let _ = items.autostart.set_checked(now);
    }
    autostart::installed().then_some(now)
}

#[tauri::command]
fn finish_onboarding(app: AppHandle) {
    if let Some(p) = onboarded_marker(&app) {
        let _ = std::fs::write(p, "1");
    }
}

// —— 看屏（总览里的实时画面） ——

/// 面板订阅画面。每帧一条二进制消息：2 字节头长度（小端）+ JSON 头 + JPEG。
/// 走 Channel 的原始字节，不转 base64，30 帧/秒也不卡界面线程。
#[tauri::command]
fn subscribe_frames(app: AppHandle, channel: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>) {
    let Some(e) = engine(&app) else { return };
    e.set_frame_sink(Some(std::sync::Arc::new(move |f: FrameOut| {
        let head = serde_json::json!({
            "dev": f.dev, "display": f.display, "seq": f.frame.seq, "w": f.frame.w, "h": f.frame.h,
            "region": f.frame.region, "cursor": f.frame.cursor,
        })
        .to_string();
        let mut buf = Vec::with_capacity(2 + head.len() + f.frame.jpeg.len());
        buf.extend_from_slice(&(head.len() as u16).to_le_bytes());
        buf.extend_from_slice(head.as_bytes());
        buf.extend_from_slice(&f.frame.jpeg);
        let _ = channel.send(tauri::ipc::InvokeResponseBody::Raw(buf));
    })));
}

#[tauri::command]
fn watch_screen(app: AppHandle, dev: String, display: String, want: Want) {
    if let Some(e) = engine(&app) {
        e.watch(&dev, &display, want);
    }
}

#[tauri::command]
fn unwatch_screen(app: AppHandle, dev: String, display: String) {
    if let Some(e) = engine(&app) {
        e.unwatch(&dev, &display);
    }
}

#[tauri::command]
fn frame_ack(app: AppHandle, dev: String, display: String) {
    if let Some(e) = engine(&app) {
        e.frame_ack(&dev, &display);
    }
}

/// 在总览画面上直接操作那台电脑
#[tauri::command]
fn view_input(app: AppHandle, dev: String, input: ViewInput) {
    if let Some(e) = engine(&app) {
        e.view_input(&dev, input);
    }
}

/// 总览：把文件放到那台电脑画面里的这个位置（nx, ny：0..1）
#[tauri::command]
async fn drop_files(app: AppHandle, dev: String, display: String, nx: f32, ny: f32, paths: Vec<String>) -> serde_json::Value {
    let Some(e) = engine(&app) else { return serde_json::json!({ "ok": false, "error": "notRunning" }) };
    let rx = e.drop_files(&dev, &display, nx, ny, paths.into_iter().map(std::path::PathBuf::from).collect());
    rx.await.unwrap_or_else(|_| serde_json::json!({ "ok": false, "error": "engine" }))
}

/// 总览：截那台电脑这块屏（全分辨率）放进本机剪贴板
#[tauri::command]
async fn shot_to_clipboard(app: AppHandle, dev: String, display: Option<String>) -> serde_json::Value {
    let Some(e) = engine(&app) else { return serde_json::json!({ "ok": false, "error": "notRunning" }) };
    // 核心自己会在等太久时回失败
    let rx = e.shot_to_clipboard(&dev, display, None, false);
    rx.await.unwrap_or_else(|_| serde_json::json!({ "ok": false, "error": "engine" }))
}

#[tauri::command]
fn cancel_transfer(app: AppHandle, id: u64) {
    if let Some(e) = engine(&app) {
        e.cancel_transfer(id);
    }
}

/// 本机能否截屏（Mac：屏幕录制）。prompt=true：用户刚打开「实时画面」，请求权限
#[tauri::command]
fn screen_permission(app: AppHandle, prompt: bool) -> bool {
    engine(&app).map(|e| e.screen_permission(prompt)).unwrap_or(false)
}

/// Mac：打开「屏幕与系统录音」设置页
#[tauri::command]
fn open_screen_settings() {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture").spawn();
}

/// 重新打开本软件（Mac 刚允许屏幕录制后要重开才生效）。先起一个等旧进程退出的小脚本再打开，避开单实例锁
#[tauri::command]
fn relaunch(app: AppHandle) {
    ultralinking_core::logfile::leaving("重新打开");
    #[cfg(target_os = "macos")]
    if let Some(bundle) = std::env::current_exe().ok().and_then(|p| p.ancestors().nth(3).map(|b| b.to_path_buf())).filter(|b| b.extension().is_some_and(|e| e == "app")) {
        let pid = std::process::id();
        let script = format!("while kill -0 {pid} 2>/dev/null; do sleep 0.2; done; open \"$0\"");
        let _ = std::process::Command::new("/bin/sh").arg("-c").arg(script).arg(&bundle).spawn();
        ultralinking_core::disk::flush(std::time::Duration::from_secs(3));
        app.exit(0);
        return;
    }
    ultralinking_core::disk::flush(std::time::Duration::from_secs(3));
    app.restart();
}

/// Mac：打开「辅助功能」设置页
#[tauri::command]
fn open_permission_settings() {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility").spawn();
}

/// 托盘和面板都走这里，保证两边状态一致
fn apply_collab(app: &AppHandle, on: bool) {
    if let Some(e) = engine(app) {
        e.set_collab(on);
    }
    reflect_collab(app, on);
}

/// 更新托盘和面板的显示（状态以核心库为准）
fn reflect_collab(app: &AppHandle, on: bool) {
    let state = app.state::<AppState>();
    if let Some(items) = state.items.lock().unwrap().as_ref() {
        let _ = items.toggle.set_checked(on);
    }
    refresh_tooltip_with(app, on);
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_icon_templated(Some(tray_image(on)));
    }
    let _ = app.emit("collab-mode-changed", on);
}

/// 本机电脑名：Mac 用「电脑名称」，Windows 用计算机名
pub(crate) fn computer_name() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(o) = std::process::Command::new("scutil").args(["--get", "ComputerName"]).output() {
        let n = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !n.is_empty() {
            return n;
        }
    }
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "Computer".into())
}

fn start_engine(app: &AppHandle) -> Result<Handle, String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    let handle = app.clone();
    let notify = Box::new(move |n: Notice| {
        let h = handle.clone();
        // 通知来自核心库的线程；托盘和窗口操作放到主线程做
        let n2 = n.clone();
        let _ = handle.run_on_main_thread(move || match n2 {
            // 别的电脑要配对：把面板叫出来显示配对码
            Notice::PairCode { .. } => show_panel(&h),
            // 配对成功会自动打开协同模式
            Notice::PairDone { ok: true, .. } => reflect_collab(&h, true),
            // 被看、被操控时在本机屏幕四周亮一圈边框
            // 本机键鼠交给别的电脑时，本机屏幕顶上说明它去了哪、怎么回来
            // 收文件：屏幕下方的进度提示
            Notice::Transfer { .. } => transfer::update(&h, &n2),
            Notice::Watched { .. } | Notice::ControlledBy { .. } | Notice::Focus { .. } | Notice::Keyboard { .. } | Notice::PeerSlow { .. } | Notice::AgentDriving { .. } | Notice::AgentHere { .. } => border::update(&h, Some(n2)),
            // 别的电脑想看，但本机还没给屏幕录制：把面板叫出来说明
            Notice::ScreenPermissionNeeded { .. } => show_panel(&h),
            // 别的电脑请本机弹授权：把面板叫出来，说明是谁请求的、要打开什么
            Notice::PermRequested { .. } => show_panel(&h),
            // 助手请求授权：把面板叫出来，打开「助手能做什么」
            Notice::AgentAccessRequested { .. } => show_panel(&h),
            // 鼠标键好像卡住了（点不动）：把面板叫出来，「松开」按钮用回车就能按
            Notice::ButtonStuck { ref buttons } if !buttons.is_empty() => show_panel(&h),
            // 别的电脑开 / 关了协同：本机托盘和面板跟着变
            Notice::Collab { on } => reflect_collab(&h, on),
            Notice::Prefs => apply_shared_prefs(&h),
            // 新版下好了、安装脚本在等本软件退出：收回键鼠后退出（脚本装好会把新版打开）
            Notice::UpdateRestart { .. } => {
                ultralinking_core::logfile::leaving("装新版");
                if let Some(e) = engine(&h) {
                    e.shutdown();
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
                ultralinking_core::disk::flush(std::time::Duration::from_secs(3));
                h.exit(0)
            }
            // 找光标 / 热键切到这台 / 锁住光标：光标周围亮一圈
            Notice::Ring { x, y, kind } => ring::show(&h, x, y, &kind),
            Notice::Locked { on } => {
                if let Some(items) = h.state::<AppState>().items.lock().unwrap().as_ref() {
                    let _ = items.lock.set_checked(on);
                }
            }
            Notice::LocalPref { key, value } if key == "gameEdge" => {
                let _ = h.emit("prefs-changed", serde_json::json!({ "gameEdge": value }));
            }
            Notice::LocalPref { key, value } if key == "ring" => {
                let on = value.as_bool().unwrap_or(false);
                apply_border(&h, on);
                let _ = h.emit("prefs-changed", serde_json::json!({ "ring": on }));
            }
            _ => {}
        });
        let _ = handle.emit("engine", n);
    });
    let mut cfg = ultralinking_core::Config::new(dir, computer_name(), ultralinking_core::input::native(), notify);
    cfg.control_home = true;
    cfg.build = cli::build_tag().to_string();
    cfg.extra_perms = Arc::new(FirewallPerm(app.state::<AppState>().firewall.clone()));
    tauri::async_runtime::block_on(ultralinking_core::start(cfg))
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
    let on = engine(app).map(|e| e.status().collab).unwrap_or(false);
    refresh_tooltip_with(app, on);
}

fn refresh_tooltip_with(app: &AppHandle, on: bool) {
    let state = app.state::<AppState>();
    let lang = state.lang.lock().unwrap().clone();
    let key = if on { "trayTipOn" } else { "trayTipOff" };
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
        let _ = items.lock.set_text(tray_lock_text(&l));
        let _ = items.open.set_text(i18n::t(&l, "trayOpen"));
        let _ = items.overview.set_text(i18n::t(&l, "trayOverview"));
        let _ = items.ai.set_text(i18n::t(&l, "trayAi"));
        let _ = items.update.set_text(i18n::t(&l, "trayUpdate"));
        let _ = items.autostart.set_text(i18n::t(&l, "trayAutostart"));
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
        // 必须是第一个插件：第二份进程启动时直接退出，把面板交给已经在跑的那份（不然会抢走本机控制接口）
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_panel(app)))
        .manage(AppState {
            lang: Mutex::new(i18n::system_lang()),
            items: Mutex::new(None),
            engine: Mutex::new(None),
            firewall: Arc::new(Mutex::new(None)),
            border: std::sync::atomic::AtomicBool::new(false),
        })
        .invoke_handler(tauri::generate_handler![
            release_stuck_buttons,
            agent_access,
            agent_allow,
            agent_log,
            list_devices,
            load_layout,
            save_layout,
            get_collab_mode,
            set_collab_mode,
            set_language,
            get_locales,
            found_devices,
            engine_status,
            pair_start,
            pair_code,
            pair_cancel,
            forget_device,
            enable_idle_monitors,
            relink_display,
            refresh_monitors,
            mask_display,
            unmask_all,
            take_control,
            set_lock,
            open_permission_settings,
            request_permissions,
            needs_onboarding,
            finish_onboarding,
            subscribe_frames,
            watch_screen,
            unwatch_screen,
            frame_ack,
            view_input,
            drop_files,
            shot_to_clipboard,
            cancel_transfer,
            screen_permission,
            open_screen_settings,
            relaunch,
            get_border_pref,
            set_border_pref,
            shared_prefs,
            update_status,
            update_now,
            set_shared_pref,
            get_game_edge,
            set_game_edge,
            firewall_status,
            fix_firewall,
            request_perm,
            refresh_perms,
            get_autostart,
            ai_clients,
            ai_connect,
            set_autostart
        ])
        .setup(|app| {
            // 出错时把原因和调用栈写进 panic.log（崩溃后能查出是哪一行），保留最近 64 KB
            if let Ok(dir) = app.path().app_config_dir() {
                // 平时的应用日志：ultralinking.log（交出 / 收回 / 屏变等，出问题后按时间查）
                ultralinking_core::logfile::init(&dir);
                ultralinking_core::priority::raise();
                let file = dir.join("panic.log");
                let prev = std::panic::take_hook();
                std::panic::set_hook(Box::new(move |info| {
                    // 交出键鼠时光标是透明、冻结的：先恢复，免得出错后本机看不见光标
                    ultralinking_core::input::emergency_restore();
                    let bt = std::backtrace::Backtrace::force_capture();
                    let thread = std::thread::current().name().unwrap_or("?").to_string();
                    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    let entry = format!("--- {secs} v{} thread {thread}\n{info}\n{bt}\n", env!("CARGO_PKG_VERSION"));
                    let mut old = std::fs::read_to_string(&file).unwrap_or_default();
                    if old.len() > 64 * 1024 {
                        // 从整行开始留：正好切在一个汉字中间的话，这里会再出错，软件就直接退出了
                        let cut = old.bytes().skip(old.len() - 32 * 1024).position(|b| b == b'\n').map_or(old.len(), |i| old.len() - 32 * 1024 + i + 1);
                        old = old[cut..].to_string();
                    }
                    let _ = std::fs::create_dir_all(file.parent().unwrap_or(std::path::Path::new(".")));
                    let _ = std::fs::write(&file, old + &entry);
                    // 出错前的日志也要留下
                    ultralinking_core::disk::flush(std::time::Duration::from_millis(500));
                    prev(info);
                }));
            }
            if border_marker(app.handle()).is_some_and(|m| m.exists()) {
                app.state::<AppState>().border.store(true, std::sync::atomic::Ordering::Relaxed);
            }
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

            match start_engine(app.handle()) {
                Ok(h) => *app.state::<AppState>().engine.lock().unwrap() = Some(h),
                Err(e) => eprintln!("核心启动失败：{e}"),
            }
            let collab = engine(app.handle()).map(|e| e.status().collab).unwrap_or(false);
            // 共用偏好：别的电脑上选过的语言、边框开关，这台一打开就照着来
            if let Some(p) = engine(app.handle()).map(|e| e.prefs()) {
                if let Some(l) = p.get("lang").and_then(|v| v.as_str()) {
                    *app.state::<AppState>().lang.lock().unwrap() = i18n::normalize(l);
                }
            }

            let l = app.state::<AppState>().lang.lock().unwrap().clone();
            let toggle = CheckMenuItem::with_id(app, "toggle", i18n::t(&l, "trayCollab"), true, collab, None::<&str>)?;
            let open = MenuItem::with_id(app, "open", i18n::t(&l, "trayOpen"), true, None::<&str>)?;
            let overview = MenuItem::with_id(app, "overview", i18n::t(&l, "trayOverview"), true, None::<&str>)?;
            let ai = MenuItem::with_id(app, "ai", i18n::t(&l, "trayAi"), true, None::<&str>)?;
            let update = MenuItem::with_id(app, "update", i18n::t(&l, "trayUpdate"), true, None::<&str>)?;
            let lock = CheckMenuItem::with_id(app, "lock", tray_lock_text(&l), true, false, Some("Ctrl+Alt+L"))?;
            let sep = PredefinedMenuItem::separator(app)?;
            // 开机自动运行：装好的版本第一次运行时默认打开，这里可以关
            if let Ok(dir) = app.path().app_config_dir() {
                autostart::first_run_default(&dir);
            }
            let auto = CheckMenuItem::with_id(app, "autostart", i18n::t(&l, "trayAutostart"), autostart::installed(), autostart::enabled(), None::<&str>)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let quit = MenuItem::with_id(app, "quit", i18n::t(&l, "trayQuit"), true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&toggle, &lock, &open, &overview, &ai, &sep, &auto, &update, &sep2, &quit])?;
            *app.state::<AppState>().items.lock().unwrap() = Some(TrayItems {
                autostart: auto.clone(),
                toggle: toggle.clone(),
                lock: lock.clone(),
                open: open.clone(),
                overview: overview.clone(),
                ai: ai.clone(),
                update: update.clone(),
                quit: quit.clone(),
            });

            TrayIconBuilder::with_id("main")
                .icon_templated(tray_image(collab))
                .tooltip(i18n::t(&l, if collab { "trayTipOn" } else { "trayTipOff" }))
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "toggle" => {
                        let on = !engine(app).map(|e| e.status().collab).unwrap_or(false);
                        apply_collab(app, on);
                    }
                    "lock" => {
                        // 以核心的状态为准（Locked 通知回来再勾上）
                        if let Some(e) = engine(app) {
                            e.set_lock(None);
                        }
                    }
                    // 检查更新：打开面板的设置，那里显示版本和进度；有新版就下载、装好自动重启
                    "update" => {
                        if let Some(e) = engine(app) {
                            let _ = e.update(ultralinking_core::update::Want::Latest);
                        }
                        show_panel(app);
                        let _ = app.emit("open-view", "update");
                    }
                    "open" | "overview" | "ai" => {
                        show_panel(app);
                        // ai：面板打开「连接 AI 助手」
                        let view = match event.id.as_ref() { "open" => "arrange", v => v };
                        let _ = app.emit("open-view", view);
                    }
                    "autostart" => {
                        let on = !autostart::enabled();
                        let _ = autostart::set(on);
                        // 以实际结果为准（比如写注册表失败）
                        if let Some(items) = app.state::<AppState>().items.lock().unwrap().as_ref() {
                            let _ = items.autostart.set_checked(autostart::enabled());
                        }
                    }
                    "quit" => {
                        ultralinking_core::logfile::leaving("在托盘菜单里点了退出");
                        // 先收回键鼠、恢复光标，再退出
                        if let Some(e) = engine(app) {
                            e.shutdown();
                        }
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        ultralinking_core::disk::flush(std::time::Duration::from_secs(3));
                        app.exit(0)
                    }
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

            // 第一次打开（或基础权限还没给）：立刻请求权限，并打开面板显示引导
            // Windows：后台查防火墙；没放行就把面板叫出来，引导里一键放行
            #[cfg(windows)]
            {
                let h = app.handle().clone();
                std::thread::spawn(move || {
                    let s = firewall::state();
                    *h.state::<AppState>().firewall.lock().unwrap() = Some(s);
                    if let Some(e) = engine(&h) {
                        e.refresh_perms();
                    }
                    if s != firewall::State::Ok {
                        let h2 = h.clone();
                        let _ = h.run_on_main_thread(move || show_panel(&h2));
                    }
                });
            }
            if needs_onboarding(app.handle().clone()) {
                if let Some(e) = engine(app.handle()) {
                    e.request_permissions();
                }
                show_panel(app.handle());
            }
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
