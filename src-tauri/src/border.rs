//! 被看、被操控时，在本机每块屏的四周亮一圈边框，顶上一句说明：谁在看、怎么停。
//! 边框窗口透明、置顶、不接收鼠标，不挡任何操作。

use std::sync::Mutex;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use ultralinking_core::Notice;

#[derive(Default)]
struct State {
    watched: Vec<String>,
    controlled: Option<String>,
    /// 本机的键鼠交给了哪台电脑（光标在本机藏起来了，要告诉人它去哪了、怎么回来）
    away: Option<String>,
    /// 键鼠交过去的那台没跟上（名字, 是不是已经还给本机了）
    slow: Option<(String, bool)>,
    /// 只有键盘跟去了别的电脑（那台刚被它自己的鼠标点过），鼠标还在本机
    keyboard: Option<String>,
    /// AI 助手正经由这台电脑操作本机（不管蓝框开关，总是亮）
    agent_here: Option<String>,
    /// 本机的 AI 助手正在操作这台（Some((名字, 是不是本机)))
    agent_driving: Option<(String, bool)>,
    /// 当前开着的边框窗口
    labels: Vec<String>,
    text: String,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// 每次重画加一：后台线程建好窗口时若已经有更新的状态（比如提示已经该消失了），就不再显示旧的
static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 新窗口的网页还没加载好时 eval 会丢：第一次的文字放在地址的 # 里，网页自己读
fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// 在主线程调用。n = 新通知；None = 只按当前状态重画（换语言、显示器变了）
pub fn update(app: &AppHandle, n: Option<Notice>) {
    let gen = GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let mut g = STATE.lock().unwrap();
    let st = g.get_or_insert_with(State::default);
    match n {
        Some(Notice::Watched { names }) => st.watched = names,
        Some(Notice::ControlledBy { name, .. }) => st.controlled = name,
        Some(Notice::Focus { dev, name }) => st.away = dev.map(|d| name.unwrap_or(d)),
        Some(Notice::PeerSlow { dev, name, back }) => st.slow = dev.map(|d| (name.unwrap_or(d), back)),
        Some(Notice::Keyboard { dev, name }) => st.keyboard = dev.map(|d| name.unwrap_or(d)),
        Some(Notice::AgentHere { by }) => st.agent_here = by,
        Some(Notice::AgentDriving { dev, name, local }) => st.agent_driving = dev.map(|d| (name.unwrap_or(d), local)),
        _ => {}
    }
    let lang = app.state::<crate::AppState>().lang.lock().unwrap().clone();
    let t = |k: &str| crate::i18n::t(&lang, k);
    let keys = if cfg!(target_os = "macos") { "Ctrl+Option+Esc" } else { "Ctrl+Alt+Esc" };
    // away：只亮顶上那枚说明，不亮整圈（本机没有被别人操作）
    // 蓝框是可选的（默认关）：关着时被看、被操控都不建窗口；键鼠去了别的电脑的那枚灰色说明始终显示
    let ring = crate::border_on(app);
    let (controlled, watched_any) = if ring { (st.controlled.clone(), !st.watched.is_empty()) } else { (None, false) };
    // AI 在操作：安全提示，不受蓝框开关影响
    let agent = match (&st.agent_here, &st.agent_driving) {
        (Some(by), _) => Some((t("borderAgentHere").replace("{name}", by), t("borderAgentStop").replace("{keys}", keys), false)),
        (None, Some((_, true))) => Some((t("borderAgentLocal"), t("borderAgentStop").replace("{keys}", keys), false)),
        (None, Some((name, false))) => Some((t("borderAgentDriving").replace("{name}", name), t("borderAgentStop").replace("{keys}", keys), true)),
        _ => None,
    };
    // 那台没跟上：比「键鼠在哪」更要紧，先说这个
    let slow = st.slow.as_ref().map(|(name, back)| {
        if *back {
            (t("borderSlowBack").replace("{name}", name), t("borderSlowBackHint"), true)
        } else {
            (t("borderSlow").replace("{name}", name), t("borderAwayHint").replace("{keys}", keys), true)
        }
    });
    let (text, hint, away) = if let Some(a) = slow.or(agent) { a } else { match (&controlled, &st.away, !watched_any) {
        (Some(c), _, _) => (t("borderControlled").replace("{name}", c), t("borderHint"), false),
        (None, Some(a), _) => (t("borderAway").replace("{name}", a), t("borderAwayHint").replace("{keys}", keys), true),
        (None, None, false) => (t("borderWatched").replace("{names}", &st.watched.join("、")), t("borderHint"), false),
        (None, None, true) => match &st.keyboard {
            Some(k) => (t("borderKeyboard").replace("{name}", k), t("borderKeyboardHint").replace("{keys}", keys), true),
            None => (String::new(), String::new(), false),
        },
    } };
    if text.is_empty() {
        for l in st.labels.drain(..) {
            if let Some(w) = app.get_webview_window(&l) {
                let _ = w.close();
            }
        }
        st.text.clear();
        return;
    }
    let displays = crate::engine(app).and_then(|e| e.devices().into_iter().find(|d| d.local)).map(|d| d.displays).unwrap_or_default();
    let want: Vec<String> = (0..displays.len()).map(|i| format!("border-{i}")).collect();
    for l in st.labels.iter().filter(|l| !want.contains(l)) {
        if let Some(w) = app.get_webview_window(l) {
            let _ = w.close();
        }
    }
    // 建窗口要回到主线程排队：在主线程上直接 build 会在 Windows 上把面板卡死（「未响应」），所以放到别的线程做
    let jobs: Vec<(String, ultralinking_core::geometry::Display)> = want.iter().cloned().zip(displays.iter().cloned()).collect();
    let (app2, text2, hint2) = (app.clone(), text.clone(), hint.clone());
    std::thread::spawn(move || {
        for (label, d) in jobs {
            let w = match app2.get_webview_window(&label) {
                Some(w) => w,
                None => {
                    let b = WebviewWindowBuilder::new(&app2, &label, WebviewUrl::App(format!("border.html#{}", pct(&serde_json::json!([text2, hint2, away]).to_string())).into()))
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
                            eprintln!("边框窗口建不了：{e}");
                            continue;
                        }
                    }
                }
            };
            // Mac 的系统坐标是点（= 逻辑像素），Windows 是物理像素
            #[cfg(target_os = "macos")]
            {
                let _ = w.set_position(tauri::LogicalPosition::new(d.x as f64, d.y as f64));
                let _ = w.set_size(tauri::LogicalSize::new(d.width as f64, d.height as f64));
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = w.set_position(tauri::PhysicalPosition::new(d.x, d.y));
                let _ = w.set_size(tauri::PhysicalSize::new(d.width, d.height));
            }
            if GEN.load(std::sync::atomic::Ordering::SeqCst) != gen {
                return; // 已经有更新的状态，交给那一次处理（它会关掉或改写这些窗口）
            }
            let _ = w.set_ignore_cursor_events(true);
            let _ = w.eval(format!("window.setBorder && setBorder({}, {}, {})", js_str(&text2), js_str(&hint2), away));
            let _ = w.show();
        }
    });
    st.labels = want;
    st.text = text;
}
