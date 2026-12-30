//! 键鼠：采集（控制方）和注入（被控方）。
//!
//! 平台层只做三件事：把系统的键鼠事件交给 [`Hub`]、按 Hub 的要求吞掉或放行；冻结/隐藏/恢复光标；把收到的事件注入系统。
//! 什么时候该交给别的电脑，由 Hub 按「本机通往别的电脑的边」同步判断，不经过网络线程，
//! 所以光标推到边上的那一下就能接住，不会先在本机抖一下。

use std::time::{Duration, Instant};
use crate::geometry::{Display, Side, Zone};
use crate::keymap;
use crate::switch::{DoubleTap, EdgeGate, SwitchCfg, Verdict};
use std::collections::HashSet;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, RwLock,
};
use tokio::sync::mpsc::UnboundedSender;

#[cfg(target_os = "macos")]
mod drag_mac;
#[cfg(target_os = "macos")]
mod mac_ddc;
#[cfg(target_os = "macos")]
mod mac_display;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod drag_win;
#[cfg(target_os = "windows")]
mod win_backlight;
#[cfg(windows)]
mod win_display;
#[cfg(target_os = "windows")]
mod windows;
pub mod virt;

/// 我们自己注入的事件带这个标记，采集时认出来跳过，避免自己控制自己
pub const MAGIC: usize = 0x554C_5043; // "ULPC"

/// 采集到的、要交给引擎的事件
#[derive(Debug, Clone, PartialEq)]
pub enum Captured {
    /// 光标推出了本机某条通往别的电脑的边，本机已冻结光标
    Cross { display: String, side: Side, x: i32, y: i32 },
    /// 逻辑点
    Motion { dx: f32, dy: f32 },
    Button { b: u8, down: bool },
    Wheel { dx: i32, dy: i32 },
    Key { hid: u16, down: bool },
    /// 急停：Ctrl+Alt+Esc（Mac 上 Ctrl+Option+Esc），立刻回到本机
    Escape,
    /// 本机物理鼠标在本机点了一下（键鼠没交出去时）：键盘该回到/跟到这台
    LocalClick,
    /// 拖着别的电脑传来的文件时本机物理左键松开了（先拦下：文件没取完就等取完再放下）
    DropRelease,
    /// 热键直达第几台电脑（修饰键 + 1..9）
    SwitchTo(u8),
    /// 热键锁住 / 放开光标（修饰键 + L）
    ToggleLock,
    /// 连按两下 Ctrl：找光标
    FindCursor,
    /// 本机开着的屏全都给了别的电脑（系统不让全停，留着一块开着、显示器在显示别人）：本机键鼠一动，
    /// 就交给现在显示这块屏的那台，光标落在对应的位置。本机已冻结光标
    Stranded { display: String, x: i32, y: i32 },
}

/// 光标拖着东西离开本机屏边时，本机系统里有没有一次拖放
#[derive(Debug, Clone, PartialEq)]
pub enum DragProbe {
    /// 没在拖放（选文字、拖窗口之类）：什么都没动
    None,
    /// 在拖放：拖着这些文件（可能为空 = 拖的不是文件）。本机这次拖放已经安全结束在一个不接收的小窗口上
    Drag(Vec<std::path::PathBuf>),
}

/// 接着但没启用的显示器
#[derive(Debug, Clone, PartialEq)]
pub struct IdleMonitor {
    pub name: String,
    pub link: Option<crate::monitor::Link>,
}

pub trait Platform: Send + Sync + 'static {
    fn os(&self) -> &'static str;
    fn displays(&self) -> Vec<Display>;
    /// 安装系统钩子，开始把事件交给 hub
    fn start(&self, hub: Arc<Hub>) -> Result<(), String>;
    /// 有没有采集/注入键鼠的权限（Mac：辅助功能）。prompt=true 时弹系统授权框
    fn trusted(&self, prompt: bool) -> bool;
    /// 冻结并隐藏本机光标（可能在钩子线程里被调用，要快）
    fn grab(&self, x: i32, y: i32);
    /// 恢复光标，warp 给出时移到那里
    fn ungrab(&self, warp: Option<(i32, i32)>);
    fn cursor(&self) -> (i32, i32);
    /// buttons：当前按着的键位图（bit0 左 bit1 右 bit2 中），Mac 要据此发拖动事件
    fn inject_move(&self, x: i32, y: i32, dx: i32, dy: i32, buttons: u8);
    fn inject_button(&self, b: u8, down: bool, x: i32, y: i32);
    fn inject_wheel(&self, dx: i32, dy: i32);
    /// held：此刻按着的所有键（HID），Mac 要据此设置修饰键标志
    fn inject_key(&self, hid: u16, down: bool, held: &HashSet<u16>);
    /// 光标出现在被控电脑上时调用（例如 Mac 上取消隐藏）
    fn show_cursor(&self) {}
    /// 协同模式关着时停用钩子（不再经过本程序，零开销），打开时恢复。start 之后才有意义
    fn set_active(&self, _on: bool) {}
    /// 重新装一遍钩子，排到钩子链最前面。Windows 会悄悄摘掉回调慢过的钩子，别的程序后装的钩子也排在前面；
    /// 进「操作」（要靠钩子认急停）时调一次
    fn refresh_hooks(&self) {}
    /// 系统级热键 Ctrl+Alt+Esc（Windows RegisterHotKey）：不经过钩子链，别的程序的钩子吞不掉，
    /// 也能挡住系统把它当 Alt+Esc 切窗口。在大图「操作」期间开着
    fn set_esc_hotkey(&self, _on: bool) {}
    /// (x, y) 所在的屏上，最前面的窗口是不是全屏（游戏、全屏视频、演示）。全屏时不从屏边交出键鼠，
    /// 不然游戏里把光标推到屏边（比如拖视角）就会把键鼠交给别的电脑，游戏里什么都点不了
    fn fullscreen_at(&self, _x: i32, _y: i32) -> bool {
        false
    }
    /// 把本机光标移到 (x, y)（不交出控制）。用来把光标挡在「给别的电脑用」的屏外
    fn warp(&self, _x: i32, _y: i32) {}
    /// on：把前台的输入法临时切到英文（中文/日文输入法不再把字母当拼音），记下原来的；off：切回原来的
    fn ascii_input(&self, _on: bool) {}
    /// 现在不该从屏边交出键鼠：前台程序把光标藏起来了或者锁在窗口里（全屏游戏、绘图软件拖动时）。
    /// 只在光标顶到通往别的电脑的边时才问，不影响平时的开销
    fn edge_blocked(&self) -> bool {
        false
    }
    /// 系统眼里这个鼠标键（0 左 1 右 2 中 3/4 侧键，逻辑键）现在按着吗；不知道就 None
    fn button_down(&self, _b: u8) -> Option<bool> {
        None
    }
    /// 能不能把屏从桌面上暂时摘掉（Windows：SetDisplayConfig；Mac：系统内部接口 CGSConfigureDisplayEnabled，找不到就只挡光标）
    fn can_detach(&self) -> bool {
        false
    }
    /// 系统里一块屏自己出现了，算不算有人把显示器切过来 / 在系统设置里启用了它（Mac 的转接头接法线路常断常接，不算）
    fn appear_is_operation(&self) -> bool {
        self.can_detach()
    }
    /// 把这些屏从桌面上摘掉（「给别的电脑用」）。会阻塞一两秒，不要在钩子或引擎线程里调
    fn detach_displays(&self, _ids: &[String]) -> Result<(), String> {
        Err("unsupported".into())
    }
    /// 把摘掉的屏全部恢复到原来的排列
    fn restore_displays(&self) -> Result<(), String> {
        Err("unsupported".into())
    }
    /// 光标拖着东西要离开本机（左键按着）：本机正在拖放吗？拖的是哪些文件？
    /// 在拖放时要把它安全结束（不能落进光标下的程序里），最多阻塞几百毫秒
    fn drag_probe(&self) -> DragProbe {
        DragProbe::None
    }
    /// 在 (x, y) 放一个小窗口：下一次左键按在它上面时，从它发起一次系统拖放，拖着这些文件。
    /// native：这些是本机自己的原文件（拖出去又拖回来的），和在本机直接拖一样，移动还是复制由接收的程序定；
    /// 否则是收来的副本，只许复制。
    /// 返回时窗口已经就绪；拖放结束时调 done(放下了没有)。不支持时返回 false
    fn drag_source(&self, _paths: Vec<std::path::PathBuf>, _x: i32, _y: i32, _native: bool, _done: Box<dyn FnOnce(bool) + Send>) -> bool {
        false
    }
    /// 把左键准确地按在刚放好的小窗口上（真鼠标可能已经挪开了几十像素）
    fn drag_press(&self, x: i32, y: i32) {
        self.inject_button(0, true, x, y);
    }
    /// 马上结束 drag_source 发起的那次拖放，不放下任何东西，并放开左键。还没真正开始的也算（以后也不会再开始）
    fn drag_cancel(&self) {}
    /// DDC/CI：显示器现在的输入源（VCP 0x60）。慢（几十毫秒），不要在钩子或引擎线程里调
    /// 显示器的电源状态（DDC/CI VCP 0xD6：1 开着，2 待机，3 挂起，4 关（软），5 关（电源键））。读不到 None
    /// 让电脑和这块显示器重新协商画面格式（降一档再升回）。显示器切过来后电脑以为在送画面、显示器却黑着时用
    fn relink_display(&self, _id: &str) -> bool {
        false
    }
    /// 能不能重新协商（Windows 可以；Mac 还没有）
    fn can_relink(&self) -> bool {
        false
    }

    fn ddc_power(&self, _id: &str) -> Option<u16> {
        None
    }
    /// 屏的亮度（外接屏 DDC/CI、内屏系统接口），只在同一台上读写同一把尺，0 = 最暗。慢，不能调的屏 None
    fn backlight(&self, _id: &str) -> Option<u16> {
        None
    }
    fn set_backlight(&self, _id: &str, _level: u16) -> bool {
        false
    }
    fn ddc_input(&self, _id: &str) -> Option<u16> {
        None
    }
    /// DDC/CI：让显示器切到这个输入源
    fn ddc_set_input(&self, _id: &str, _code: u16) -> bool {
        false
    }
    /// DDC/CI 能力字符串（显示器自己报的，里面有它支持哪些输入源）。要读一两秒，按型号读一次就记住
    fn ddc_capabilities(&self, _id: &str) -> Option<String> {
        None
    }
    /// 能不能读显示器的输入源（DDC/CI），用来自动识别一块接在两台电脑上的显示器此刻在显示谁
    fn can_read_input(&self) -> bool {
        false
    }
    /// 距离本机最后一次键盘鼠标操作多少毫秒；不知道时 None
    fn idle_ms(&self) -> Option<u64> {
        crate::power::idle_ms()
    }
    /// 本机现在锁着屏吗
    fn screen_locked(&self) -> bool {
        crate::power::locked()
    }
    /// 立刻锁屏
    fn lock_screen(&self) -> bool {
        crate::power::lock_now()
    }
    /// 不让系统因闲置关显示器、睡眠；返回的东西丢掉就放开
    fn keep_awake(&self) -> Option<Box<dyn std::any::Any + Send>> {
        crate::power::keep_awake().map(|a| Box::new(a) as Box<dyn std::any::Any + Send>)
    }
    /// 显示器遮罩（见 mask.rs）：照 want 遮，马上返回。on_key：真键盘按了 Shift+Esc；fail：遮不了（原因）
    fn set_mask(&self, want: crate::mask::Want, on_key: Box<dyn Fn() + Send + Sync>, fail: crate::mask::Fail) {
        #[cfg(any(windows, target_os = "macos"))]
        crate::mask::set(want, on_key, fail);
        #[cfg(not(any(windows, target_os = "macos")))]
        let _ = (want, on_key, fail);
    }
    /// 本机用什么接口接这块屏
    fn monitor_link(&self, _id: &str) -> Option<crate::monitor::Link> {
        None
    }
    /// 请系统在显示器变化时（插拔、分辨率、缩放、排列、睡醒）调 changed。可能在任意线程、一次变化调好几次。
    /// 返回 false：这个系统不会通知，只能轮询
    /// 系统要睡眠（true）/ 醒来（false）时调用 changed。Windows 收 WM_POWERBROADCAST；不支持的系统什么也不做
    fn watch_sleep(&self, _changed: Arc<dyn Fn(bool) + Send + Sync>) {}
    fn watch_displays(&self, _changed: Arc<dyn Fn() + Send + Sync>) -> bool {
        false
    }
    /// 线接着、系统却没启用的显示器（Windows「仅电脑屏幕」、被断开的屏）。快，可以在后台读显示器时顺便读
    fn idle_monitors(&self) -> Vec<IdleMonitor> {
        vec![]
    }
    /// 把接着但没启用的显示器都启用（扩展到它们）
    fn enable_idle_monitors(&self) -> Result<(), String> {
        Err("unsupported".into())
    }
    /// 诊断：本机能读 DDC 的接口各配给了哪块屏
    fn monitor_diag(&self) -> Vec<String> {
        vec![]
    }
}

/// 出错退出前调用（panic 钩子里）：把透明的系统光标换回来、解开光标冻结。
/// 不经过引擎，也不需要 Platform 实例；没交出控制时调用也无害
pub fn emergency_restore() {
    #[cfg(target_os = "macos")]
    macos::emergency_restore();
    #[cfg(target_os = "windows")]
    windows::emergency_restore();
}

/// 当前平台的实现；不支持的平台（Linux 等）用虚拟实现，只能当被测对象
pub fn native() -> Arc<dyn Platform> {
    #[cfg(target_os = "macos")]
    return Arc::new(macos::Mac::new());
    #[cfg(target_os = "windows")]
    return Arc::new(windows::Win::new());
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    return Arc::new(virt::Virtual::new(vec![]));
}

const BUTTON_BASE: u16 = 0x1000;

/// 按着的修饰键（左右不分）：1 Ctrl、2 Alt/Option、4 Shift、8 Win/⌘
fn mods_of(down: &HashSet<u16>) -> u8 {
    let has = |a: u16, b: u16| down.contains(&a) || down.contains(&b);
    (has(keymap::L_CTRL, keymap::R_CTRL) as u8) * crate::switch::M_CTRL
        | (has(keymap::L_ALT, keymap::R_ALT) as u8) * crate::switch::M_ALT
        | (has(keymap::L_SHIFT, keymap::R_SHIFT) as u8) * crate::switch::M_SHIFT
        | (has(keymap::L_GUI, keymap::R_GUI) as u8) * crate::switch::M_GUI
}

#[derive(Default)]
struct Held {
    /// 本机物理上按着的键和鼠标键（鼠标键 = BUTTON_BASE + b）
    down: HashSet<u16>,
    /// 交出控制时就按着的：它们松开的事件要还给本机，不然本机会以为一直按着
    pass_up: HashSet<u16>,
    /// 物理松开时吞掉的键（已经代为松开过）
    swallow: HashSet<u16>,
}

/// 钩子诊断（`ultralinking status` 里的 hook）：钩子真的收到键了吗、急停有没有在拦
/// 本机真鼠标（不是注入的）上次动的时刻（进程启动后的毫秒，0 = 没动过）：
/// 被控时系统光标对不上注入位置，只有本机的人刚动过鼠标才以系统光标为准；否则只是系统处理落后，不拽回
pub static LOCAL_MOVE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 键鼠交出期间，本机光标被系统重新跟鼠标关联（Mac）、动了，钩子已经当场冻住的次数：
/// 这时键鼠照常只给别的电脑，不是本机的人在本机用，引擎不要因此收回
pub static GRAB_DRIFTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 别的程序合成的点击（没当成本机的人点的）次数
pub static FOREIGN_CLICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 记着按着、系统说已经松开而纠正过来的鼠标键次数
pub static BUTTON_FIXES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
pub fn mono_ms() -> u64 {
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}
pub fn note_local_move() {
    LOCAL_MOVE_MS.store(mono_ms(), std::sync::atomic::Ordering::Relaxed);
}
fn local_moved_within(at: &std::sync::atomic::AtomicU64, ms: u64) -> bool {
    let t = at.load(std::sync::atomic::Ordering::Relaxed);
    t != 0 && mono_ms().saturating_sub(t) <= ms
}

/// Windows 系统悄悄摘掉了钩子、看门狗重新装上的次数（status.hook.revives）
pub static HOOK_REVIVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static KEYS_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static ESC_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 最近一次按下 Esc 时按着的修饰键：bit0 Ctrl、bit1 Alt、bit2 Shift、bit3 Win
pub static ESC_MODS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub static ESC_WATCH: AtomicBool = AtomicBool::new(false);
/// 最近一次光标顶到通往别的电脑的边时怎么处理的（`status` 里的 edge）：0 没有、1 交出去了、
/// 2 屏幕刚变过、3 光标被藏起或锁住、4 前台是全屏游戏。EDGE_AT 是那一刻（Unix 毫秒）
/// 设置「玩游戏时也能从屏边切走」（只存本机，默认关）。关着时，全屏游戏或藏起 / 锁住光标的程序在前台，
/// 键鼠不会从屏边离开这台电脑——不管键鼠是本机的，还是别的电脑交过来的；要走就按急停键
pub static GAME_EDGE: AtomicBool = AtomicBool::new(false);
pub static EDGE_LAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub static EDGE_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn edge_reason(code: u8) -> &'static str {
    ["none", "handed", "screensChanging", "cursorHiddenOrLocked", "fullscreenGame", "localMouseTookBack", "justBumped", "corner", "waitingSecondPush", "lockedHere", "waitingDwell", "justCrossed"].get(code as usize).copied().unwrap_or("none")
}
/// 拖放诊断：平台代码记下最近一步做了什么（status.drag 里能看到），远程排查用
pub static DRAG_NOTE: Mutex<String> = Mutex::new(String::new());

pub(crate) fn drag_note(s: impl Into<String>) {
    *DRAG_NOTE.lock().unwrap() = s.into();
}

pub(crate) fn note_edge(code: u8) {
    let before = EDGE_LAST.swap(code, Ordering::Relaxed);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let last = EDGE_AT.swap(ms, Ordering::Relaxed);
    // 推到了通往别的电脑的边却没过去：记下原因（人看到的是「撞墙」）。一直顶着只记一次
    if code > 1 && (code != before || ms.saturating_sub(last) > 2000) {
        log::info!("推到屏边没过去：{}", edge_reason(code));
    }
}
/// 最近按下的三个键的原始值（Windows：虚拟键码<<24 | 扫描码<<8 | 标志），诊断用
pub static LAST_RAW: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
pub fn note_raw(v: u64) {
    let a = LAST_RAW[1].load(Ordering::Relaxed);
    LAST_RAW[2].store(a, Ordering::Relaxed);
    let b = LAST_RAW[0].load(Ordering::Relaxed);
    LAST_RAW[1].store(b, Ordering::Relaxed);
    LAST_RAW[0].store(v, Ordering::Relaxed);
}

pub struct Hub {
    grabbed: AtomicBool,
    zones: RwLock<Vec<Zone>>,
    displays: RwLock<Vec<Display>>,
    /// 标成「给别的电脑用」的本机屏：系统以为它还接着（显示器切到了别的电脑），光标不该进去
    away: RwLock<HashSet<String>>,
    /// 本机在排列里被别的电脑隔开的两块屏（见 World::separated）：系统里挨着也不让光标直接过去
    separated: RwLock<HashSet<(String, String)>>,
    /// 交出控制时所在屏的缩放，用来把原生位移换成逻辑点
    scale: Mutex<f64>,
    held: Mutex<Held>,
    /// 在总览大图里「操作」别的电脑时（键鼠没交出去）也要认急停：Windows 会把 Ctrl+Alt+Esc 当 Alt+Esc 吞掉，面板收不到
    esc_watch: AtomicBool,
    /// 上次查全屏的时间和结果：光标顶在边上时每次移动都会问，查一次管 0.5 秒
    fs_cache: Mutex<Option<(std::time::Instant, String, bool)>>,
    /// 屏幕刚变过（插拔、显示器唤醒、改分辨率）：系统会把光标挪到别处，可能正好压在屏边上，这一小会儿不从屏边交出键鼠
    displays_at: Mutex<Option<std::time::Instant>>,
    /// 刚被那台电脑「请回来」（另一只鼠标进了那台）：光标停在屏边上，手一碰又会过去把对方挤走，
    /// 两只鼠标来回抢。被请回来后一小会儿不从屏边交出
    bumped_at: Mutex<Option<std::time::Instant>>,
    /// 本机光标最近确实在的那块屏（钩子报的位置落在里面时记下；交回本机落点时按落点记）。
    /// 光标位置落在已知的屏之外时（顶出桌面、或者屏单还没更新），只有这块屏的边算数
    last_on: Mutex<Option<String>>,
    /// 上次因为「本机没有能用的屏」交出去的时刻（交不出去时别每动一下都试）
    stranded_at: Mutex<Option<std::time::Instant>>,
    /// 只把键盘交给别的电脑（鼠标留在本机）：别的电脑上的鼠标刚点过，键盘跟着它走
    kb_follow: AtomicBool,
    /// 本机正拖着别的电脑传来的文件：物理左键松开先拦下交给引擎
    hold_up: AtomicBool,
    /// 热键、防误切、找光标的设置（共用偏好里来）
    switch: RwLock<SwitchCfg>,
    /// 本机光标的防误切状态
    gate: Mutex<EdgeGate>,
    /// gate 里有没有正在等的（平时不用每次移动都去锁它）
    gate_busy: AtomicBool,
    /// 光标锁在这台电脑上：推到屏边也不走（热键切换照样能走）
    locked: AtomicBool,
    tap: Mutex<DoubleTap>,
    /// 热键吞掉了按下，松开也吞掉
    eaten: Mutex<HashSet<u16>>,
    /// 在边上停够了再交出时要从别的线程回调自己
    me: std::sync::Weak<Hub>,
    tx: UnboundedSender<Captured>,
    platform: Arc<dyn Platform>,
}

impl Hub {
    pub fn new(platform: Arc<dyn Platform>, tx: UnboundedSender<Captured>) -> Arc<Hub> {
        Arc::new_cyclic(|me| Hub {
            grabbed: AtomicBool::new(false),
            zones: RwLock::new(Vec::new()),
            displays: RwLock::new(platform.displays()),
            away: RwLock::new(HashSet::new()),
            separated: RwLock::new(HashSet::new()),
            scale: Mutex::new(1.0),
            held: Mutex::new(Held::default()),
            esc_watch: AtomicBool::new(false),
            fs_cache: Mutex::new(None),
            displays_at: Mutex::new(None),
            bumped_at: Mutex::new(None),
            last_on: Mutex::new(None),
            stranded_at: Mutex::new(None),
            kb_follow: AtomicBool::new(false),
            hold_up: AtomicBool::new(false),
            switch: RwLock::new(SwitchCfg::default()),
            gate: Mutex::new(EdgeGate::default()),
            gate_busy: AtomicBool::new(false),
            locked: AtomicBool::new(false),
            tap: Mutex::new(DoubleTap::default()),
            eaten: Mutex::new(HashSet::new()),
            me: me.clone(),
            tx,
            platform,
        })
    }

    pub fn set_switch(&self, c: SwitchCfg) {
        *self.switch.write().unwrap() = c;
        self.gate.lock().unwrap().reset();
        self.gate_busy.store(false, Ordering::Release);
    }

    pub fn switch_cfg(&self) -> SwitchCfg {
        self.switch.read().unwrap().clone()
    }

    pub fn set_locked(&self, on: bool) {
        self.locked.store(on, Ordering::Release);
    }

    pub fn locked(&self) -> bool {
        self.locked.load(Ordering::Acquire)
    }

    /// 推到通往别处的边上这一下过不过（锁住、四角、停一下、连推两下）。Wait 时安排到点再查一次
    fn gate_push(&self, z: &Zone, x: i32, y: i32) -> bool {
        if self.locked() {
            note_edge(9);
            return false;
        }
        let Some(d) = self.displays.read().unwrap().iter().find(|d| d.id == z.display).cloned() else { return true };
        let cfg = self.switch.read().unwrap().clone();
        let mut g = self.gate.lock().unwrap();
        let v = g.push(&cfg, &d, z.side, x, y, Instant::now());
        self.gate_busy.store(g.waiting(), Ordering::Release);
        drop(g);
        match v {
            Verdict::Go => true,
            Verdict::Hold(code) => {
                note_edge(code);
                false
            }
            Verdict::Wait(after) => {
                note_edge(10);
                // 停着不动时系统不再报移动：到点自己再查一次
                if let Some(me) = self.me.upgrade() {
                    std::thread::spawn(move || {
                        std::thread::sleep(after + Duration::from_millis(5));
                        me.dwell_fire();
                    });
                }
                false
            }
        }
    }

    /// 停够了：光标还在那条边上就交出去
    fn dwell_fire(&self) {
        if self.grabbed() || self.locked() {
            return;
        }
        let cfg = self.switch.read().unwrap().clone();
        let Some((display, side)) = self.gate.lock().unwrap().due(&cfg, Instant::now()) else { return };
        let (x, y) = self.platform.cursor();
        let zones = self.zones.read().unwrap();
        let Some(z) = zones
            .iter()
            .find(|z| {
                let (along, at) = match z.side {
                    Side::Left | Side::Right => (y, x),
                    Side::Top | Side::Bottom => (x, y),
                };
                z.display == display && z.side == side && (at - z.at).abs() <= 1 && along >= z.from && along < z.to
            })
            .cloned()
        else {
            return;
        };
        drop(zones);
        if self.displays_settling() || self.just_bumped() || self.game_holds(x, y) != 1 {
            return;
        }
        let cfg2 = cfg.clone();
        let Some(d) = self.displays.read().unwrap().iter().find(|d| d.id == z.display).cloned() else { return };
        if cfg2.corners && crate::switch::in_corner(&d, z.side, x, y) {
            return;
        }
        self.gate.lock().unwrap().reset();
        self.gate_busy.store(false, Ordering::Release);
        note_edge(1);
        let (cx, cy) = match z.side {
            Side::Left | Side::Right => (z.at, y),
            Side::Top | Side::Bottom => (x, z.at),
        };
        if self.begin_grab(cx, cy, Some(&z.display)) {
            let _ = self.tx.send(Captured::Cross { display: z.display, side: z.side, x: cx, y: cy });
        }
    }

    /// 热键：按下的是「修饰键 + 1..9 / L」吗。返回要交给引擎的动作
    fn hotkey(&self, down: &HashSet<u16>, code: u16) -> Option<Captured> {
        let want = self.switch.read().unwrap().mods;
        if want == 0 || mods_of(down) != want {
            return None;
        }
        match code {
            0x1E..=0x26 => Some(Captured::SwitchTo((code - 0x1E + 1) as u8)),
            0x59..=0x61 => Some(Captured::SwitchTo((code - 0x59 + 1) as u8)),
            0x0F => Some(Captured::ToggleLock),
            _ => None,
        }
    }

    pub fn platform(&self) -> &Arc<dyn Platform> {
        &self.platform
    }

    pub fn set_esc_watch(&self, on: bool) {
        let was = self.esc_watch.load(Ordering::Acquire);
        if on && !was {
            self.platform.refresh_hooks();
        }
        if on != was {
            self.platform.set_esc_hotkey(on);
        }
        self.esc_watch.store(on, Ordering::Release);
        ESC_WATCH.store(on, Ordering::Relaxed);
    }

    /// 系统热键触发的急停（Windows RegisterHotKey）
    pub fn hotkey_escape(&self) {
        if self.esc_watch.load(Ordering::Acquire) || self.grabbed() {
            ESC_SEEN.fetch_add(1, Ordering::Relaxed);
            ESC_MODS.store(0x13, Ordering::Relaxed); // 0x10 = 由系统热键触发
            let _ = self.tx.send(Captured::Escape);
        }
    }

    /// 键盘跟到别的电脑（on）/ 回到本机。开的那一刻按着的键，松开时还给本机
    pub fn set_kb_follow(&self, on: bool) {
        let mut h = self.held.lock().unwrap();
        if on && !self.kb_follow.load(Ordering::Acquire) && !self.grabbed() {
            h.pass_up = h.down.iter().copied().filter(|&c| c < BUTTON_BASE).collect();
        } else if !on && !self.grabbed() {
            h.pass_up.clear();
        }
        self.kb_follow.store(on, Ordering::Release);
    }

    pub fn set_hold_up(&self, on: bool) {
        self.hold_up.store(on, Ordering::Release);
    }

    /// 本机物理上按着这个键吗（HID 码）
    pub fn key_down(&self, hid: u16) -> bool {
        self.held.lock().unwrap().down.contains(&hid)
    }

    /// 本机物理上按着这个鼠标键吗
    pub fn is_down(&self, b: u8) -> bool {
        self.held.lock().unwrap().down.contains(&(BUTTON_BASE + b as u16))
    }

    /// 交出控制时就按着的这个鼠标键，松开时也交给对方（拖着文件过去了：在那边放下），不还给本机
    /// 这个键在本机已经代为松开了：物理松开时吞掉，本机、别的电脑都不再给
    pub fn swallow_up(&self, b: u8) {
        let code = BUTTON_BASE + b as u16;
        let mut h = self.held.lock().unwrap();
        h.pass_up.remove(&code);
        h.swallow.insert(code);
    }

    pub fn adopt_button(&self, b: u8) {
        self.held.lock().unwrap().pass_up.remove(&(BUTTON_BASE + b as u16));
    }

    pub fn kb_follow(&self) -> bool {
        self.kb_follow.load(Ordering::Acquire)
    }

    pub fn grabbed(&self) -> bool {
        self.grabbed.load(Ordering::Acquire)
    }

    pub fn set_zones(&self, z: Vec<Zone>) {
        *self.zones.write().unwrap() = z;
    }

    pub fn zones(&self) -> Vec<Zone> {
        self.zones.read().unwrap().clone()
    }

    pub fn displays(&self) -> Vec<Display> {
        self.displays.read().unwrap().clone()
    }

    pub fn set_displays(&self, d: Vec<Display>) {
        let mut cur = self.displays.write().unwrap();
        if !cur.is_empty() && *cur != d {
            *self.displays_at.lock().unwrap() = Some(std::time::Instant::now());
        }
        *cur = d;
    }

    /// 键鼠被那台电脑退回来了（别的鼠标进了那台）
    pub fn bumped(&self) {
        *self.bumped_at.lock().unwrap() = Some(std::time::Instant::now());
    }

    fn just_bumped(&self) -> bool {
        self.bumped_at.lock().unwrap().is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(800))
    }

    fn displays_settling(&self) -> bool {
        self.displays_at.lock().unwrap().is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1500))
    }

    pub fn set_separated(&self, s: HashSet<(String, String)>) {
        *self.separated.write().unwrap() = s;
    }

    /// 光标从本机一块屏直接走进了排列里隔着别的电脑的另一块（系统里它们挨着）：挡回原来那块屏的边上
    fn keep_apart(&self, x: i32, y: i32, dx: f64, dy: f64) -> Option<(i32, i32)> {
        let sep = self.separated.read().unwrap();
        if sep.is_empty() {
            return None;
        }
        let ds = self.displays.read().unwrap();
        let (px, py) = ((x as f64 - dx).round() as i32, (y as f64 - dy).round() as i32);
        let to = ds.iter().find(|d| d.contains(x, y))?;
        let from = ds.iter().find(|d| d.contains(px, py))?;
        if from.id == to.id || !sep.contains(&(from.id.clone(), to.id.clone())) {
            return None;
        }
        Some((x.clamp(from.x, from.x + (from.width as i32 - 1).max(0)), y.clamp(from.y, from.y + (from.height as i32 - 1).max(0))))
    }

    pub fn set_away(&self, a: HashSet<String>) {
        *self.away.write().unwrap() = a;
    }

    /// 光标能去的本机屏（去掉标成「给别的电脑用」的）
    pub fn usable_displays(&self) -> Vec<Display> {
        let away = self.away.read().unwrap();
        self.displays.read().unwrap().iter().filter(|d| !away.contains(&d.id)).cloned().collect()
    }

    /// 本机的屏全都标成了「给别的电脑用」、光标就在其中一块上：返回这块屏（键鼠该交给显示它的那台）
    fn stranded(&self, x: i32, y: i32) -> Option<String> {
        let away = self.away.read().unwrap();
        if away.is_empty() {
            return None;
        }
        let ds = self.displays.read().unwrap();
        if ds.is_empty() || !ds.iter().all(|d| away.contains(&d.id)) {
            return None;
        }
        ds.iter().find(|d| d.contains(x, y)).or(ds.first()).map(|d| d.id.clone())
    }

    /// (x, y) 落在「给别的电脑用」的屏上时，挡回光标原来所在的那块屏的边上；不需要挡时返回 None。
    /// 只在有屏被标记时才多做一次查找，平时零开销
    fn confine(&self, x: i32, y: i32, dx: f64, dy: f64) -> Option<(i32, i32)> {
        let away = self.away.read().unwrap();
        if away.is_empty() {
            return None;
        }
        let ds = self.displays.read().unwrap();
        ds.iter().find(|d| d.contains(x, y) && away.contains(&d.id))?;
        let (px, py) = ((x as f64 - dx).round() as i32, (y as f64 - dy).round() as i32);
        let dist = |d: &Display, x: i32, y: i32| {
            let ex = (d.x - x).max(x - (d.x + d.width as i32 - 1)).max(0) as i64;
            let ey = (d.y - y).max(y - (d.y + d.height as i32 - 1)).max(0) as i64;
            ex * ex + ey * ey
        };
        let home = ds.iter().filter(|d| !away.contains(&d.id)).min_by_key(|d| dist(d, px, py))?;
        // 屏在变（转屏、拔插）的那一瞬间宽高可能是 0：别让 clamp 的上限小于下限
        Some((x.clamp(home.x, home.x + (home.width as i32 - 1).max(0)), y.clamp(home.y, home.y + (home.height as i32 - 1).max(0))))
    }

    fn begin_grab(&self, x: i32, y: i32, display: Option<&str>) -> bool {
        // 交出去之前先对一下鼠标键：记错成「左键按着」会把这次当成拖着东西过边（就地松开、吞掉下一次松开、查拖放）
        self.reconcile_buttons();
        if self.grabbed.swap(true, Ordering::AcqRel) {
            return false;
        }
        let ds = self.displays.read().unwrap();
        let d = display.and_then(|id| ds.iter().find(|d| d.id == id)).or_else(|| ds.iter().find(|d| d.contains(x, y)));
        *self.scale.lock().unwrap() = d.map(|d| d.scale).unwrap_or(1.0).max(0.1);
        drop(ds);
        let mut h = self.held.lock().unwrap();
        h.pass_up = h.down.clone();
        drop(h);
        self.platform.grab(x, y);
        true
    }

    /// 引擎主动交出（地图总览里点「操控」）
    pub fn force_grab(&self) -> bool {
        let (x, y) = self.platform.cursor();
        self.begin_grab(x, y, None)
    }

    /// 收回控制。warp：光标回来的位置（本机系统坐标）
    pub fn release(&self, warp: Option<(i32, i32)>) {
        if let Some((x, y)) = warp {
            let ds = self.displays.read().unwrap();
            let d = ds.iter().find(|d| d.contains(x, y));
            *self.last_on.lock().unwrap() = d.map(|d| d.id.clone());
            if let Some(d) = d {
                self.gate.lock().unwrap().landed(d, x, y, Instant::now());
            }
        }
        if self.grabbed.swap(false, Ordering::AcqRel) {
            self.held.lock().unwrap().pass_up.clear();
            self.platform.ungrab(warp);
        }
    }

    /// 键鼠该不该留在这台电脑上：1 可以走；3 光标被藏起或锁住；4 前台是全屏游戏。
    /// 设置里开了「玩游戏时也能从屏边切走」就总是 1。本机交出去、别的电脑交过来的键鼠离开，都按这个判断
    pub fn game_holds(&self, x: i32, y: i32) -> u8 {
        if GAME_EDGE.load(Ordering::Relaxed) {
            1
        } else if self.platform.edge_blocked() {
            3
        } else if self.fullscreen(x, y) {
            4
        } else {
            1
        }
    }

    /// 别的电脑交过来的键鼠推到了本机的屏边：前台在玩游戏就留下（记进诊断），返回 false
    pub fn may_leave(&self, x: i32, y: i32) -> bool {
        let why = self.game_holds(x, y);
        note_edge(if why == 1 { 1 } else { why });
        why == 1
    }

    /// 光标所在那块屏上是不是全屏游戏。查一次要几毫秒（窗口列表），按屏缓存半秒：
    /// 光标换到另一块屏就重新查，不会拿别的屏的结果
    fn fullscreen(&self, x: i32, y: i32) -> bool {
        let screen = self
            .displays
            .read()
            .unwrap()
            .iter()
            .find(|d| x >= d.x && y >= d.y && x < d.x + d.width as i32 && y < d.y + d.height as i32)
            .map(|d| d.id.clone())
            .unwrap_or_default();
        let now = std::time::Instant::now();
        let mut c = self.fs_cache.lock().unwrap();
        if let Some((t, ref id, v)) = *c {
            if *id == screen && now.duration_since(t) < std::time::Duration::from_millis(500) {
                return v;
            }
        }
        let v = self.platform.fullscreen_at(x, y);
        *c = Some((now, screen, v));
        v
    }

    /// 返回 true 表示吞掉这个事件（本机不处理）
    pub fn on_motion(&self, x: i32, y: i32, dx: f64, dy: f64) -> bool {
        if dx != 0.0 || dy != 0.0 {
            note_local_move();
        }
        if self.grabbed() {
            let s = *self.scale.lock().unwrap();
            return self.forward(Captured::Motion { dx: (dx / s) as f32, dy: (dy / s) as f32 });
        }
        if let Some(d) = self.stranded(x, y) {
            let mut at = self.stranded_at.lock().unwrap();
            if at.is_none_or(|t| t.elapsed() > std::time::Duration::from_millis(1500)) {
                *at = Some(std::time::Instant::now());
                drop(at);
                if self.begin_grab(x, y, Some(&d)) {
                    let _ = self.tx.send(Captured::Stranded { display: d, x, y });
                }
                return true;
            }
            return false;
        }
        // 进了「给别的电脑用」的屏：当成顶在原来那块屏的边上（那条边通往别的电脑就照常交出去）
        let confined = self.confine(x, y, dx, dy).or_else(|| self.keep_apart(x, y, dx, dy));
        let (x, y) = confined.unwrap_or((x, y));
        let zones = self.zones.read().unwrap();
        // 光标已经顶在边上时，系统可能报告一次「没动」的移动（鼠标在动、光标被屏边挡住），也算往外推
        let still = dx == 0.0 && dy == 0.0;
        // 一条边只对它自己那块屏算数：光标在那块屏上、上一下还在那块屏（这一下刚越过边）、或者不在任何本机屏里（顶出了桌面）。
        // 系统里挨着、排列里不挨着的另一块本机屏上的光标，坐标再对得上也不是在顶这条边（12-17 True_Dragon：ASUS 里往右走被当成顶笔记本屏右边）
        // 光标位置落在已知的屏之外：只算光标最近确实在的那块屏的边（顶出了桌面）；连那块也不知道就哪条边都不算
        // （12-17：屏单没跟上时，落在 ASUS 上的光标不属于任何屏，曾被当成顶着笔记本屏的右边）
        let (on, was) = {
            let ds = self.displays.read().unwrap();
            let (px, py) = ((x as f64 - dx).round() as i32, (y as f64 - dy).round() as i32);
            let on = ds.iter().find(|d| d.contains(x, y)).map(|d| d.id.clone());
            let was = ds.iter().find(|d| d.contains(px, py)).map(|d| d.id.clone());
            let mut last = self.last_on.lock().unwrap();
            let was = was.or_else(|| last.clone());
            if on.is_some() {
                *last = on.clone();
            }
            (on, was)
        };
        let own = |z: &Zone| on.as_ref() == Some(&z.display) || was.as_ref() == Some(&z.display);
        let hit = zones.iter().filter(|z| own(z)).find(|z| {
            let (along, push) = match z.side {
                Side::Right => (y, x >= z.at && (dx > 0.0 || still)),
                Side::Left => (y, x <= z.at && (dx < 0.0 || still)),
                Side::Bottom => (x, y >= z.at && (dy > 0.0 || still)),
                Side::Top => (x, y <= z.at && (dy < 0.0 || still)),
            };
            push && along >= z.from && along < z.to
        });
        // 这一下在往通往别处的边外推（Windows 钩子里的坐标常常已经越过边几个像素，那不算「退回来」）
        let pushing = hit.is_some();
        // 游戏这类程序藏起光标、锁住鼠标或者全屏时，光标常常顶在屏边上：这时交出去，游戏里就点不了了
        let hit = hit.cloned().filter(|_| {
            let why = if self.displays_settling() {
                2
            } else if self.just_bumped() {
                6
            } else {
                self.game_holds(x, y)
            };
            note_edge(why);
            why == 1
        });
        // 落点按边上的位置算：越过边的那几个像素不算进防误切的位置
        let hit = hit.filter(|z| {
            let (ex, ey) = match z.side {
                Side::Left | Side::Right => (z.at, y),
                Side::Top | Side::Bottom => (x, z.at),
            };
            self.gate_push(z, ex, ey)
        });
        let Some(z) = hit else {
            drop(zones);
            if !pushing && self.gate_busy.load(Ordering::Acquire) && !still {
                let mut g = self.gate.lock().unwrap();
                // 往边外推的那几下已经在 gate_push 里算过了；其余的移动看是不是从边上退回来了
                g.moved(x, y);
                self.gate_busy.store(g.waiting(), Ordering::Release);
            }
            if let Some((cx, cy)) = confined {
                self.platform.warp(cx, cy);
                return true;
            }
            return false;
        };
        drop(zones);
        // 落点按边上的位置算（Windows 钩子里的坐标可能已经越过边一点）
        let (cx, cy) = match z.side {
            Side::Left | Side::Right => (z.at, y),
            Side::Top | Side::Bottom => (x, z.at),
        };
        if self.begin_grab(cx, cy, Some(&z.display)) {
            let _ = self.tx.send(Captured::Cross { display: z.display, side: z.side, x: cx, y: cy });
        }
        true
    }

    pub fn on_button(&self, b: u8, down: bool) -> bool {
        self.on_press(BUTTON_BASE + b as u16, down, Captured::Button { b, down })
    }

    /// 别的程序合成的鼠标键（自动化工具、AI 的 computer use、远程控制软件），不是本机的人按的：
    /// 照常记按键状态、照常交给系统或别的电脑，只是不算「本机的人在这里点了一下」——
    /// 不然 12-21 LexZeon 上 computer use 每点一下，Mac Studio 和 True_Dragon 的键盘都被拉过去
    pub fn on_button_from(&self, b: u8, down: bool, foreign: bool) -> bool {
        if foreign && down && !self.grabbed() {
            let code = BUTTON_BASE + b as u16;
            let mut h = self.held.lock().unwrap();
            h.down.insert(code);
            h.swallow.remove(&code);
            KEYS_SEEN.fetch_add(1, Ordering::Relaxed);
            FOREIGN_CLICKS.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.on_button(b, down)
    }

    /// 鼠标键的记录和系统对不上时以系统为准：记着按着、系统说早松开了（松开事件没经过钩子——
    /// Windows 摘过慢钩子、别的钩子吞了）就当已经松开。只在本机用着键鼠时调（那时钩子不拦鼠标键，系统状态是准的）。
    /// 返回纠正了几个
    pub fn reconcile_buttons(&self) -> u32 {
        if self.grabbed() {
            return 0;
        }
        let mut h = self.held.lock().unwrap();
        let mut fixed = 0;
        for b in 0..5u8 {
            let code = BUTTON_BASE + b as u16;
            if h.down.contains(&code) && self.platform.button_down(b) == Some(false) {
                h.down.remove(&code);
                h.pass_up.remove(&code);
                fixed += 1;
            }
        }
        if fixed > 0 {
            BUTTON_FIXES.fetch_add(fixed as u64, Ordering::Relaxed);
        }
        fixed
    }

    /// 本机记着按着的鼠标键（诊断用）
    pub fn buttons_held(&self) -> Vec<u8> {
        let h = self.held.lock().unwrap();
        let mut v: Vec<u8> = (0..8u8).filter(|b| h.down.contains(&(BUTTON_BASE + *b as u16))).collect();
        v.sort();
        v
    }

    pub fn on_key(&self, hid: u16, down: bool) -> bool {
        self.on_press(hid, down, Captured::Key { hid, down })
    }

    fn on_press(&self, code: u16, down: bool, ev: Captured) -> bool {
        let mut h = self.held.lock().unwrap();
        if down {
            h.down.insert(code);
            h.swallow.remove(&code);
        } else {
            h.down.remove(&code);
            if h.swallow.remove(&code) {
                return true;
            }
        }
        KEYS_SEEN.fetch_add(1, Ordering::Relaxed);
        if down && code == keymap::ESC {
            ESC_SEEN.fetch_add(1, Ordering::Relaxed);
            let has = |a: u16, b: u16| h.down.contains(&a) || h.down.contains(&b);
            let m = has(keymap::L_CTRL, keymap::R_CTRL) as u8
                | (has(keymap::L_ALT, keymap::R_ALT) as u8) << 1
                | (has(keymap::L_SHIFT, keymap::R_SHIFT) as u8) << 2
                | (has(keymap::L_GUI, keymap::R_GUI) as u8) << 3;
            ESC_MODS.store(m, Ordering::Relaxed);
        }
        if code < BUTTON_BASE {
            // 热键：吞掉这个键（按下和松开），交给引擎
            if !down && self.eaten.lock().unwrap().remove(&code) {
                return true;
            }
            if down {
                if let Some(act) = self.hotkey(&h.down, code) {
                    self.eaten.lock().unwrap().insert(code);
                    drop(h);
                    let _ = self.tx.send(act);
                    return true;
                }
            }
            let is_ctrl = code == keymap::L_CTRL || code == keymap::R_CTRL;
            let others = h.down.iter().any(|&c| c != keymap::L_CTRL && c != keymap::R_CTRL);
            if self.tap.lock().unwrap().key(is_ctrl, down, others, Instant::now()) && self.switch.read().unwrap().find {
                let _ = self.tx.send(Captured::FindCursor);
            }
        } else if down {
            self.tap.lock().unwrap().clear();
        }
        if !self.grabbed() && code == BUTTON_BASE && !down && self.hold_up.load(Ordering::Acquire) {
            drop(h);
            if self.tx.send(Captured::DropRelease).is_ok() {
                return true;
            }
            self.hold_up.store(false, Ordering::Release);
            return false;
        }
        if !self.grabbed() && code >= BUTTON_BASE {
            // 本机物理鼠标在本机点了一下：键盘回到这台；别的电脑的键盘也跟过来（引擎决定发不发）
            if down {
                drop(h);
                let _ = self.tx.send(Captured::LocalClick);
            }
            return false;
        }
        if !self.grabbed() && self.kb_follow.load(Ordering::Acquire) {
            if !down && h.pass_up.remove(&code) {
                return false;
            }
            if down && code == keymap::ESC {
                let ctrl = h.down.contains(&keymap::L_CTRL) || h.down.contains(&keymap::R_CTRL);
                let alt = h.down.contains(&keymap::L_ALT) || h.down.contains(&keymap::R_ALT);
                if ctrl && alt {
                    drop(h);
                    let _ = self.tx.send(Captured::Escape);
                    return true;
                }
            }
            drop(h);
            return self.forward(ev);
        }
        if !self.grabbed() {
            if down && code == keymap::ESC && self.esc_watch.load(Ordering::Acquire) {
                let ctrl = h.down.contains(&keymap::L_CTRL) || h.down.contains(&keymap::R_CTRL);
                let alt = h.down.contains(&keymap::L_ALT) || h.down.contains(&keymap::R_ALT);
                if ctrl && alt {
                    drop(h);
                    let _ = self.tx.send(Captured::Escape);
                    return true; // 吞掉，别让系统当 Alt+Esc 切走窗口
                }
            }
            return false;
        }
        if !down && h.pass_up.remove(&code) {
            return false; // 交出前就按着的，松开还给本机
        }
        if down && code == keymap::ESC {
            let ctrl = h.down.contains(&keymap::L_CTRL) || h.down.contains(&keymap::R_CTRL);
            let alt = h.down.contains(&keymap::L_ALT) || h.down.contains(&keymap::R_ALT);
            if ctrl && alt {
                drop(h);
                let _ = self.tx.send(Captured::Escape);
                return true;
            }
        }
        drop(h);
        self.forward(ev)
    }

    pub fn on_wheel(&self, dx: i32, dy: i32) -> bool {
        if !self.grabbed() {
            return false;
        }
        self.forward(Captured::Wheel { dx, dy })
    }

    /// 交出控制期间把事件交给引擎。引擎已经不在了（出错退出）时，键鼠不能继续被吞掉：
    /// 立刻收回、恢复光标，这个事件也还给本机，不然这台电脑就点不动、打不了字了
    fn forward(&self, ev: Captured) -> bool {
        if self.tx.send(ev).is_ok() {
            return true;
        }
        self.held.lock().unwrap().pass_up.clear();
        self.kb_follow.store(false, Ordering::Release);
        if self.grabbed.swap(false, Ordering::AcqRel) {
            self.platform.ungrab(None);
        }
        false
    }
}

/// 被控方：把收到的位移变成系统光标位置，推到屏边时报告从哪条边出去
pub struct Injector {
    p: Arc<dyn Platform>,
    pos: (f64, f64),
    buttons: u8,
    keys: HashSet<u16>,
    wheel_acc: (i32, i32),
    /// 已经报告过推出边了，等光标往回走或下一次 Enter 再报告
    leaving: bool,
    /// 相对位移取整后剩下的零头，攒到下一次：游戏里慢慢转视角不丢（缩放 1.25 时每次 1 像素会被吃掉两成）
    frac: (f64, f64),
    /// 最近注入过的光标位置。系统光标比注入慢一拍（Mac 事件异步投递、Windows SendInput 还要过钩子），
    /// 读到的是几帧前的位置时不能当成「本机的人动了鼠标」把位置拽回去，不然光标会往回跳（抽搐）
    recent: std::collections::VecDeque<(i32, i32, Instant)>,
    /// 系统光标从什么时候起对不上注入位置（本机的人没动鼠标）：对不上太久才以系统光标为准
    off_since: Option<Instant>,
    /// 本机真鼠标上次动的时刻（平时就是 LOCAL_MOVE_MS；测试里各用各的）
    local_move: &'static std::sync::atomic::AtomicU64,
    /// 替别的电脑按着的键记在这个文件里（按着时有、全松开就删）：程序被强杀、崩溃、更新时被结束，
    /// 下次启动照着它补发松开，不然系统一直以为那个键按着（12-24 True_Dragon 右键一直按着，左键、触控板都点不了）
    held_file: Option<std::path::PathBuf>,
    pub stats: InjectStats,
}

/// 记在文件里的「替别的电脑按着的键」
#[derive(serde::Serialize, serde::Deserialize, Default, Debug, PartialEq)]
pub struct HeldRecord {
    pub buttons: u8,
    pub keys: Vec<u16>,
}

/// 被控方注入统计：`status.inject`，看抽搐是不是光标被拽回
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InjectStats {
    /// 收到的位移
    pub moves: u64,
    /// 系统光标落后于注入、没有拽回（以前每次都会往回跳）
    pub lag_skips: u64,
    /// 以系统光标为准重新对齐（本机的人动了鼠标、或被别的程序挪了）
    pub resyncs: u64,
    /// 系统光标落后注入最久多少毫秒
    pub max_lag_ms: u64,
}

/// 注入过的位置记这么久：系统忙的时候光标能落后几百毫秒（Mac 上见过注入一次就卡 0.7 秒）
const TRAIL: Duration = Duration::from_secs(2);
/// 最多记多少个（1000Hz 鼠标的 2 秒）
const RECENT: usize = 2048;
/// 本机的人正动着自己的鼠标时，只有最近这么久注入的位置才算「光标落后」，更早的算他挪过去的
const TRAIL_LOCAL: Duration = Duration::from_millis(130);

/// 推出边：从哪块屏的哪条边、边上的哪个点（系统坐标）
#[derive(Debug, Clone, PartialEq)]
pub struct Push {
    pub display: String,
    pub side: Side,
    pub x: i32,
    pub y: i32,
}

impl Injector {
    pub fn new(p: Arc<dyn Platform>) -> Injector {
        Injector {
            p,
            pos: (0.0, 0.0),
            buttons: 0,
            keys: HashSet::new(),
            wheel_acc: (0, 0),
            leaving: false,
            frac: (0.0, 0.0),
            recent: std::collections::VecDeque::new(),
            off_since: None,
            local_move: &LOCAL_MOVE_MS,
            held_file: None,
            stats: InjectStats::default(),
        }
    }

    /// 用这个文件记按着的键。上次没松开就退出了（文件还在）：先补发松开，返回补松了哪些
    pub fn use_held_file(&mut self, path: std::path::PathBuf) -> Option<HeldRecord> {
        let left = crate::disk::read(&path).ok().and_then(|b| serde_json::from_slice::<HeldRecord>(&b).ok());
        crate::disk::remove(&path);
        self.held_file = Some(path);
        let rec = left.filter(|r| r.buttons != 0 || !r.keys.is_empty())?;
        let empty = HashSet::new();
        for &k in &rec.keys {
            self.p.inject_key(k, false, &empty);
        }
        let (x, y) = self.pos();
        for b in 0..8 {
            if rec.buttons & (1 << b) != 0 {
                self.p.inject_button(b, false, x, y);
            }
        }
        Some(rec)
    }

    /// 按着的键从无到有、从有到无时更新文件（一次点击写两次，平时不写）
    fn note_held(&self, was_empty: bool) {
        let Some(path) = &self.held_file else { return };
        let empty = self.buttons == 0 && self.keys.is_empty();
        if empty == was_empty {
            if !empty {
                // 一直按着、又多按了一个：也记上
                crate::disk::replace(path, serde_json::to_vec(&self.held_record()).unwrap_or_default());
            }
            return;
        }
        if empty {
            crate::disk::remove(path);
        } else {
            crate::disk::replace(path, serde_json::to_vec(&self.held_record()).unwrap_or_default());
        }
    }

    fn held_record(&self) -> HeldRecord {
        let mut keys: Vec<u16> = self.keys.iter().copied().collect();
        keys.sort();
        HeldRecord { buttons: self.buttons, keys }
    }

    pub fn pos(&self) -> (i32, i32) {
        (self.pos.0.round() as i32, self.pos.1.round() as i32)
    }

    pub fn enter(&mut self, x: i32, y: i32) {
        self.pos = (x as f64, y as f64);
        self.leaving = false;
        self.p.show_cursor();
        self.start_from_cursor();
        self.remember(x, y);
        self.p.inject_move(x, y, 0, 0, self.buttons);
    }

    /// 总览画面上直接操作：光标跳到绝对位置（按着的键保持，Mac 上会变成拖动）
    pub fn point(&mut self, x: i32, y: i32) {
        let (ox, oy) = self.pos();
        self.pos = (x as f64, y as f64);
        self.leaving = false;
        self.start_from_cursor();
        self.remember(x, y);
        self.p.inject_move(x, y, x - ox, y - oy, self.buttons);
    }

    /// 要把光标挪去别处之前：它原来待的地方也记上，系统忙时会在那里多停一阵，不能当成被谁挪回去的
    fn start_from_cursor(&mut self) {
        let (x, y) = self.p.cursor();
        self.remember(x, y);
    }

    /// 系统光标现在在哪（诊断用）
    pub fn system_cursor(&self) -> (i32, i32) {
        self.p.cursor()
    }

    pub fn motion(&mut self, displays: &[Display], dx: f32, dy: f32) -> Option<Push> {
        if displays.is_empty() {
            return None;
        }
        self.stats.moves += 1;
        // 这台电脑的人也可能动了自己的鼠标：以系统光标为准。
        // 但系统光标常常还停在前几次注入的位置上（还没处理完），那不是人动的，不能拽回去
        let (sx, sy) = self.p.cursor();
        if (sx as f64 - self.pos.0).abs() > 2.0 || (sy as f64 - self.pos.1).abs() > 2.0 {
            // 系统光标停在不久前注入过的地方 = 只是没跟上（系统忙时能落后几百毫秒），不是谁挪的，不能拽回去。
            // 对齐以后也不清掉这些记录：还在排队的旧移动照样会一个个生效，清了就认不出来，会一直拽个没完
            let local = local_moved_within(self.local_move, 250);
            let trail = if local { TRAIL_LOCAL } else { TRAIL };
            let now = Instant::now();
            let behind = self
                .recent
                .iter()
                .rev()
                .map(|&(x, y, t)| (x, y, now.saturating_duration_since(t)))
                .take_while(|p| p.2 <= trail)
                .find(|p| (p.0 - sx).abs() <= 2 && (p.1 - sy).abs() <= 2)
                .map(|p| p.2);
            if let Some(lag) = behind {
                self.off_since = None;
                self.stats.lag_skips += 1;
                self.stats.max_lag_ms = self.stats.max_lag_ms.max(lag.as_millis() as u64);
            } else {
                // 哪次都没注入过那里：本机的人动了鼠标就马上听他的；不然对不上超过 150ms（别的程序、游戏挪了光标）才对齐
                let off = self.off_since.get_or_insert(now).elapsed();
                if local || off > Duration::from_millis(150) {
                    self.stats.resyncs += 1;
                    log::info!(
                        "被控光标按系统光标对齐：{:?} → ({sx}, {sy})（{}，对不上 {}ms，光标最多落后过 {}ms）",
                        self.pos(),
                        if local { "本机鼠标在动" } else { "别的程序挪的" },
                        off.as_millis(),
                        self.stats.max_lag_ms
                    );
                    self.pos = (sx as f64, sy as f64);
                    self.off_since = None;
                } else {
                    self.stats.lag_skips += 1;
                }
            }
        } else {
            self.off_since = None;
        }
        let (cx, cy) = self.pos();
        let d = displays.iter().find(|d| d.contains(cx, cy)).unwrap_or_else(|| {
            displays
                .iter()
                .min_by_key(|d| {
                    let ex = (d.x - cx).max(cx - (d.x + d.width as i32 - 1)).max(0) as i64;
                    let ey = (d.y - cy).max(cy - (d.y + d.height as i32 - 1)).max(0) as i64;
                    ex * ex + ey * ey
                })
                .unwrap()
        });
        let s = d.scale.max(0.1);
        let (ndx, ndy) = (dx as f64 * s, dy as f64 * s);
        let (nx, ny) = (self.pos.0 + ndx, self.pos.1 + ndy);
        let (ix, iy) = (nx.round() as i32, ny.round() as i32);
        let mut push = None;
        if displays.iter().any(|d| d.contains(ix, iy)) {
            self.pos = (nx, ny);
            self.leaving = false;
        } else {
            let (x0, y0) = (d.x as f64, d.y as f64);
            let (x1, y1) = (((d.x + d.width as i32 - 1) as f64).max(x0), ((d.y + d.height as i32 - 1) as f64).max(y0));
            let over = [(Side::Right, nx - x1), (Side::Left, x0 - nx), (Side::Bottom, ny - y1), (Side::Top, y0 - ny)];
            let side = over.iter().filter(|o| o.1 > 0.0).max_by(|a, b| a.1.total_cmp(&b.1)).map(|o| o.0);
            self.pos = (nx.clamp(x0, x1), ny.clamp(y0, y1));
            if let Some(side) = side {
                if !self.leaving {
                    let (px, py) = self.pos();
                    push = Some(Push { display: d.id.clone(), side, x: px, y: py });
                }
            }
        }
        let (px, py) = self.pos();
        let (rx, ry) = (ndx + self.frac.0, ndy + self.frac.1);
        let (ix, iy) = (rx.round(), ry.round());
        self.frac = (rx - ix, ry - iy);
        self.remember(px, py);
        self.p.inject_move(px, py, ix as i32, iy as i32, self.buttons);
        if push.is_some() {
            self.leaving = true;
        }
        push
    }

    fn remember(&mut self, x: i32, y: i32) {
        let now = Instant::now();
        if let Some(last) = self.recent.back_mut() {
            // 记的是「什么时候离开那里的」：停了很久再动，第一下系统光标还在停的地方
            last.2 = now;
            if (last.0, last.1) == (x, y) {
                return;
            }
        }
        while self.recent.len() >= RECENT || self.recent.front().is_some_and(|p| now.saturating_duration_since(p.2) > TRAIL) {
            self.recent.pop_front();
        }
        self.recent.push_back((x, y, now));
    }

    /// 替别的电脑代按着的鼠标键（诊断用）
    pub fn buttons_held(&self) -> Vec<u8> {
        (0..8u8).filter(|b| self.buttons & (1 << b) != 0).collect()
    }

    pub fn left_down(&self) -> bool {
        self.buttons & 1 != 0
    }

    /// 这个键已经由别处放开了（拖放结束在小窗口上）：记成松开，不再注入
    pub fn forget_button(&mut self, b: u8) {
        if b < 8 {
            self.buttons &= !(1 << b);
        }
    }

    /// 报告的边没有通往别处（或对方不接），允许下次再报告
    pub fn stay(&mut self) {
        self.leaving = false;
    }

    pub fn button(&mut self, b: u8, down: bool) {
        // 没按着的不发松开（换线路后控制方会补发一遍松开；拖放已经代为松开过的也不再松一次）
        if !down && b < 8 && self.buttons & (1 << b) == 0 {
            return;
        }
        let was_empty = self.buttons == 0 && self.keys.is_empty();
        let before = self.buttons;
        if b < 8 {
            if down {
                self.buttons |= 1 << b;
            } else {
                self.buttons &= !(1 << b);
            }
        }
        let (x, y) = self.pos();
        self.p.inject_button(b, down, x, y);
        if self.buttons != before {
            self.note_held(was_empty);
        }
    }

    pub fn wheel(&mut self, dx: i32, dy: i32) {
        self.wheel_acc.0 += dx;
        self.wheel_acc.1 += dy;
        self.p.inject_wheel(dx, dy);
    }

    /// 这个键现在被注入按着
    pub fn holds(&self, hid: u16) -> bool {
        self.keys.contains(&hid)
    }

    pub fn key(&mut self, hid: u16, down: bool) {
        let was_empty = self.buttons == 0 && self.keys.is_empty();
        let changed = if down {
            self.keys.insert(hid)
        } else if !self.keys.remove(&hid) {
            return; // 没按下过的键不发松开
        } else {
            true
        };
        self.p.inject_key(hid, down, &self.keys);
        if changed {
            self.note_held(was_empty);
        }
    }

    /// 控制结束或断线：把还按着的键和鼠标键都松开，避免卡键
    pub fn release_all(&mut self) {
        let keys: Vec<u16> = self.keys.iter().copied().collect();
        let was_empty = self.buttons == 0 && keys.is_empty();
        for k in keys {
            self.keys.remove(&k);
            self.p.inject_key(k, false, &self.keys);
        }
        if !was_empty && self.buttons == 0 {
            self.note_held(false);
        }
        for b in 0..8 {
            if self.buttons & (1 << b) != 0 {
                self.button(b, false);
            }
        }
        self.leaving = false;
    }
}

#[cfg(test)]
mod tests {
    /// 改全局设置 GAME_EDGE、读诊断 EDGE_LAST 的测试排着队跑，免得互相干扰
    static GAME_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    use super::virt::{Injected, Virtual};
    use super::*;

    fn disp(id: &str, w: u32, h: u32, x: i32, y: i32, scale: f64) -> Display {
        Display { id: id.into(), name: id.into(), width: w, height: h, x, y, physical_mm: [0, 0], scale }
    }

    /// 系统光标落后几拍时光标不能往回跳（以前每次都被拽回旧位置 = 抽搐）；本机的人真动了鼠标时仍以系统光标为准
    #[test]
    fn lagging_cursor_does_not_snap_back() {
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let mut inj = Injector::new(v.clone());
        let moved: &'static std::sync::atomic::AtomicU64 = Box::leak(Box::new(std::sync::atomic::AtomicU64::new(0)));
        inj.local_move = moved;
        inj.enter(100, 500);
        v.cursor_lag.store(3, std::sync::atomic::Ordering::Relaxed);
        let ds = v.displays();
        let mut xs = vec![];
        for _ in 0..50 {
            inj.motion(&ds, 4.0, 0.0);
            xs.push(inj.pos().0);
        }
        assert!(xs.windows(2).all(|w| w[1] > w[0]), "光标往回跳了：{xs:?}");
        assert_eq!(*xs.last().unwrap(), 300);
        assert_eq!(inj.stats.resyncs, 0);
        assert!(inj.stats.lag_skips > 40);
        // 系统落后很多（比记住的注入点还旧）、本机的人没动：也不拽回
        let before = inj.pos();
        v.cursor_lag.store(0, std::sync::atomic::Ordering::Relaxed);
        v.set_cursor(5, 5);
        inj.motion(&ds, 1.0, 0.0);
        assert_eq!(inj.pos(), (before.0 + 1, before.1));
        assert_eq!(inj.stats.resyncs, 0);
        // 本机的人把鼠标挪到别处
        v.cursor_lag.store(0, std::sync::atomic::Ordering::Relaxed);
        v.set_cursor(1500, 200);
        moved.store(mono_ms(), std::sync::atomic::Ordering::Relaxed);
        inj.motion(&ds, 1.0, 0.0);
        assert_eq!(inj.pos(), (1501, 200));
        assert_eq!(inj.stats.resyncs, 1);
    }

    /// 12-26 真机（True_Dragon→Mac Studio「鼠标乱飞」）：Mac 忙，光标落后注入一两百毫秒，比记住的注入点还旧。
    /// 以前每过 150ms 就当成「被别的程序挪了」拽回旧位置，拽完把记录清空，下一次更对不上，一直拽个没完
    #[test]
    fn far_behind_cursor_is_never_mistaken_for_a_jump() {
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let mut inj = Injector::new(v.clone());
        let moved: &'static std::sync::atomic::AtomicU64 = Box::leak(Box::new(std::sync::atomic::AtomicU64::new(0)));
        inj.local_move = moved;
        inj.enter(100, 500);
        let ds = v.displays();
        v.cursor_lag.store(200, std::sync::atomic::Ordering::Relaxed);
        let mut want = 100;
        for i in 0..900 {
            // 1000Hz 的鼠标，来回扫
            let dx = if (i / 200) % 2 == 0 { 7 } else { -7 };
            inj.motion(&ds, dx as f32, 0.0);
            want += dx;
            assert_eq!(inj.pos(), (want, 500), "第 {i} 下被拽走了");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(inj.stats.resyncs, 0);
        // 真被别的程序挪走了（那里从没注入过）：过一会儿照样以系统光标为准
        v.cursor_lag.store(0, std::sync::atomic::Ordering::Relaxed);
        let t = Instant::now();
        while inj.stats.resyncs == 0 {
            v.set_cursor(900, 900);
            inj.motion(&ds, 1.0, 0.0);
            assert!(t.elapsed() < Duration::from_secs(1), "没对齐");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(inj.pos(), (901, 900));
        assert!(t.elapsed() >= Duration::from_millis(150));
    }

    /// 刚进来时系统还没把光标挪到进来的地方，或者停了很久再动：也只是没跟上
    #[test]
    fn cursor_still_at_the_old_place_after_entering_is_only_behind() {
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let mut inj = Injector::new(v.clone());
        inj.local_move = Box::leak(Box::new(std::sync::atomic::AtomicU64::new(0)));
        let ds = v.displays();
        v.set_cursor(900, 300);
        inj.enter(0, 500);
        for i in 1..=60 {
            v.set_cursor(900, 300);
            inj.motion(&ds, 2.0, 0.0);
            assert_eq!(inj.pos(), (i * 2, 500));
            std::thread::sleep(Duration::from_millis(5));
        }
        let rest = inj.pos();
        v.set_cursor(rest.0, rest.1);
        std::thread::sleep(TRAIL + Duration::from_millis(50));
        for i in 1..=60 {
            inj.motion(&ds, 2.0, 0.0);
            v.set_cursor(rest.0, rest.1);
            assert_eq!(inj.pos(), (rest.0 + i * 2, 500));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(inj.stats.resyncs, 0);
    }

    #[test]
    fn hub_grabs_at_edge_and_returns_keys() {
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.5)]));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_zones(vec![Zone { display: "main".into(), side: Side::Right, from: 0, to: 1080, at: 1919, target_dev: "mac".into(), via: vec![] }]);
        // 交出前按着 Shift
        assert!(!hub.on_key(keymap::L_SHIFT, true));
        assert!(!hub.on_motion(1900, 500, 5.0, 0.0));
        assert!(!hub.grabbed());
        assert!(hub.on_motion(1920, 500, 3.0, 0.0)); // Windows 钩子里可能越过一点
        assert!(hub.grabbed());
        assert_eq!(rx.try_recv().unwrap(), Captured::Cross { display: "main".into(), side: Side::Right, x: 1919, y: 500 });
        assert!(hub.on_motion(0, 0, 3.0, -1.5));
        assert_eq!(rx.try_recv().unwrap(), Captured::Motion { dx: 2.0, dy: -1.0 });
        // 交出前按下的 Shift 松开要还给本机
        assert!(!hub.on_key(keymap::L_SHIFT, false));
        assert!(hub.on_key(0x04, true));
        assert_eq!(rx.try_recv().unwrap(), Captured::Key { hid: 0x04, down: true });
        // 急停
        hub.on_key(keymap::L_CTRL, true);
        hub.on_key(keymap::L_ALT, true);
        let _ = rx.try_recv();
        let _ = rx.try_recv();
        assert!(hub.on_key(keymap::ESC, true));
        assert_eq!(rx.try_recv().unwrap(), Captured::Escape);
        hub.release(Some((1910, 500)));
        assert!(!hub.grabbed());
        assert_eq!(v.cursor(), (1910, 500));
    }

    /// 被控时程序被强杀 / 崩溃 / 更新时被结束：替别的电脑按着的键记在文件里，下次启动补发松开
    #[test]
    fn keys_held_for_another_computer_are_released_after_a_crash() {
        let dir = std::env::temp_dir().join(format!("ulpc-held-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("injected-held.json");
        let on_disk = || {
            crate::disk::flush(std::time::Duration::from_secs(10));
            f.exists()
        };
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let mut inj = Injector::new(v.clone());
        assert!(inj.use_held_file(f.clone()).is_none());
        inj.button(1, true);
        assert!(on_disk(), "按着右键时要记下");
        inj.button(1, false);
        assert!(!on_disk(), "全松开就删掉");
        inj.button(1, true);
        inj.key(keymap::L_SHIFT, true);
        drop(inj); // 被强杀：没机会 release_all
        let v2 = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let mut inj2 = Injector::new(v2.clone());
        let r = inj2.use_held_file(f.clone()).expect("上次有没松开的");
        assert_eq!(r.buttons, 0b10);
        assert_eq!(r.keys, vec![keymap::L_SHIFT]);
        let log: Vec<Injected> = v2.log();
        assert!(log.contains(&Injected::Button { b: 1, down: false }), "{log:?}");
        assert!(log.iter().any(|e| matches!(e, Injected::Key { hid, down: false } if *hid == keymap::L_SHIFT)), "{log:?}");
        assert!(!on_disk());
        // 正常结束（release_all）也会删掉
        inj2.button(0, true);
        inj2.release_all();
        assert!(!on_disk());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 12-21：LexZeon 上 computer use 点一下，Mac Studio 和 True_Dragon 的键盘都被拉过去。
    /// 别的程序合成的点击照常给系统，但不算本机的人点的；真鼠标点照常算
    #[test]
    fn synthetic_clicks_do_not_pull_the_keyboard() {
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        assert!(!hub.on_button_from(0, true, true));
        assert!(!hub.on_button(0, false));
        assert!(rx.try_recv().is_err(), "合成的点击不该发 LocalClick");
        assert!(!hub.is_down(0));
        assert!(!hub.on_button_from(0, true, false));
        assert_eq!(rx.try_recv().unwrap(), Captured::LocalClick);
        assert!(!hub.on_button(0, false));
    }

    /// 12-21 True_Dragon：左键松开没经过钩子，之后 33 秒每次过边都被当成「左键按着」。
    /// 过边前以系统的按键状态为准；系统说不知道时照旧
    #[test]
    fn stale_left_button_is_corrected_before_crossing() {
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_zones(vec![Zone { display: "main".into(), side: Side::Right, from: 0, to: 1080, at: 1919, target_dev: "mac".into(), via: vec![] }]);
        hub.on_button(0, true);
        let _ = rx.try_recv();
        // 松开丢了：系统说早松开了
        *v.sys_buttons.lock().unwrap() = Some(0);
        assert!(hub.on_motion(1920, 500, 3.0, 0.0));
        assert!(hub.grabbed());
        assert!(!hub.is_down(0), "过边前该纠正成没按");
        hub.release(Some((1900, 500)));
        // 真按着拖过边：系统也说按着，照旧当拖着
        let _ = rx.try_recv();
        hub.on_button(0, true);
        *v.sys_buttons.lock().unwrap() = Some(1);
        assert!(hub.on_motion(1920, 600, 3.0, 0.0));
        assert!(hub.is_down(0));
        hub.release(Some((1900, 600)));
        // 系统不知道：不动
        *v.sys_buttons.lock().unwrap() = None;
        assert!(hub.on_motion(1920, 700, 3.0, 0.0));
        assert!(hub.is_down(0));
    }

    /// 连推两下：Windows 钩子报的坐标越过屏边几个像素，一直推着也只算一下
    #[test]
    fn double_push_with_overshooting_hook_coordinates() {
        let _g = GAME_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        *hub.displays_at.lock().unwrap() = None;
        hub.set_zones(vec![Zone { display: "main".into(), side: Side::Left, from: 0, to: 1080, at: 0, target_dev: "mac".into(), via: vec![] }]);
        hub.set_switch(SwitchCfg { edge: crate::switch::EdgeMode::Double, ..Default::default() });
        for i in 0..10 {
            assert!(!hub.on_motion(-8 - i, 500, -8.0, 0.0), "一直推着不该过去（第 {i} 下）");
        }
        assert!(!hub.grabbed());
        assert!(!hub.on_motion(20, 500, 20.0, 0.0));
        assert!(hub.on_motion(-10, 500, -30.0, 0.0), "退回来再推一下就过");
        assert!(hub.grabbed());
    }

    #[test]
    fn fullscreen_answer_is_per_screen_and_status_says_why() {
        let _g = GAME_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // 一块屏上是全屏游戏，另一块屏上不是：缓存不能把前一块屏的结果用到这一块
        let v = Arc::new(Virtual::new(vec![disp("a", 1920, 1080, 0, 0, 1.0), disp("b", 1920, 1080, 1920, 0, 1.0)]));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_displays(vec![disp("a", 1920, 1080, 0, 0, 1.0), disp("b", 1920, 1080, 1920, 0, 1.0)]);
        *hub.displays_at.lock().unwrap() = None;
        hub.set_zones(vec![
            Zone { display: "a".into(), side: Side::Left, from: 0, to: 1080, at: 0, target_dev: "pc2".into(), via: vec![] },
            Zone { display: "b".into(), side: Side::Right, from: 0, to: 1080, at: 3839, target_dev: "pc3".into(), via: vec![] },
        ]);
        v.fullscreen.store(true, Ordering::Relaxed);
        assert!(!hub.on_motion(0, 500, -8.0, 0.0));
        assert_eq!(edge_reason(EDGE_LAST.load(Ordering::Relaxed)), "fullscreenGame");
        v.fullscreen.store(false, Ordering::Relaxed);
        assert!(hub.on_motion(3839, 500, 8.0, 0.0), "另一块屏不是全屏，马上就能过去");
        assert_eq!(edge_reason(EDGE_LAST.load(Ordering::Relaxed)), "handed");
    }

    /// 12-17 True_Dragon：笔记本屏 DISPLAY1 右边在系统里紧挨着 ASUS（DISPLAY5），排列里中间隔着 Mac。
    /// DISPLAY1 右边（at 1919）通 Mac 的那条边只对 DISPLAY1 上（或刚越过它的边、不在别的本机屏里）的光标算数：
    /// 光标已经在 DISPLAY5 里面往右走，不能因为 x >= 1919、y 在 0..1200 就被当成顶着 DISPLAY1 的右边交给 Mac
    #[test]
    fn an_edge_only_counts_on_its_own_screen() {
        let ds = vec![disp("DISPLAY1", 1920, 1200, 0, 0, 1.25), disp("DISPLAY5", 2160, 3840, 1920, -1417, 2.5)];
        let v = Arc::new(Virtual::new(ds.clone()));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_displays(ds);
        *hub.displays_at.lock().unwrap() = None;
        hub.set_separated(HashSet::from([("DISPLAY1".to_string(), "DISPLAY5".to_string()), ("DISPLAY5".to_string(), "DISPLAY1".to_string())]));
        hub.set_zones(vec![
            Zone { display: "DISPLAY1".into(), side: Side::Right, from: 0, to: 1200, at: 1919, target_dev: "mac".into(), via: vec![] },
            Zone { display: "DISPLAY5".into(), side: Side::Left, from: -855, to: 1251, at: 1920, target_dev: "mac".into(), via: vec![] },
        ]);
        // 在 ASUS 里面往右走：不交出
        for (x, dx) in [(1921, 1.0), (1930, 6.0), (2500, 6.0), (4000, 6.0)] {
            assert!(!hub.on_motion(x, 600, dx, 0.0), "在 DISPLAY5 里 x={x} 往右走被交出去了");
            assert!(!hub.grabbed());
        }
        // 刚从 Mac 进到 ASUS 左边缘（x=1920）、继续往右（下一下在 1923）：不交出
        assert!(!hub.on_motion(1923, 600, 3.0, 0.0));
        assert!(!hub.grabbed());
        // ASUS 左边缘往左推：交给 Mac（走 DISPLAY5 自己的边）
        assert!(hub.on_motion(1920, 600, -4.0, 0.0));
        assert_eq!(rx.try_recv().unwrap(), Captured::Cross { display: "DISPLAY5".into(), side: Side::Left, x: 1920, y: 600 });
        hub.release(None);
        std::thread::sleep(std::time::Duration::from_millis(400));
        // 笔记本屏往右推：系统会把光标挪进 ASUS（越过 1~几个像素），照样交给 Mac（走 DISPLAY1 的边）
        assert!(hub.on_motion(1919, 600, 5.0, 0.0));
        assert_eq!(rx.try_recv().unwrap(), Captured::Cross { display: "DISPLAY1".into(), side: Side::Right, x: 1919, y: 600 });
        hub.release(None);
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(hub.on_motion(1922, 600, 5.0, 0.0), "上一下还在 DISPLAY1、这一下越过边进了 ASUS：仍是顶着 DISPLAY1 的边");
        assert_eq!(rx.try_recv().unwrap(), Captured::Cross { display: "DISPLAY1".into(), side: Side::Right, x: 1919, y: 600 });
    }

    /// 屏单还没跟上系统（刚启用的 ASUS 不在里面）：交回本机落在 ASUS 上的光标不属于任何已知的屏，
    /// 往右走不能被当成顶着笔记本屏的右边（12-17 build.219 True_Dragon：15 次都这样交给了 Mac）。
    /// 光标确实从笔记本屏顶出去（落在已知屏之外、上一下在笔记本屏）照常交出
    #[test]
    fn a_screen_missing_from_the_list_is_not_an_edge() {
        let d1 = vec![disp("DISPLAY1", 1920, 1200, 0, 0, 1.25)];
        let v = Arc::new(Virtual::new(d1.clone()));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_displays(d1);
        *hub.displays_at.lock().unwrap() = None;
        hub.set_zones(vec![Zone { display: "DISPLAY1".into(), side: Side::Right, from: 0, to: 1200, at: 1919, target_dev: "mac".into(), via: vec![] }]);
        // 从 Mac 交回来，落在 ASUS 左边缘（本机屏单里还没有这块屏）
        assert!(hub.force_grab());
        hub.release(Some((1920, 400)));
        std::thread::sleep(std::time::Duration::from_millis(400));
        for (x, dx) in [(1935, 15.0), (1950, 15.0), (2600, 25.0)] {
            assert!(!hub.on_motion(x, 400, dx, 0.0), "落在屏单外的 ASUS 上往右走（x={x}）被当成笔记本屏的右边交出去了");
        }
        assert!(rx.try_recv().is_err());
        // 光标回到笔记本屏，再往右顶出去：照常交给 Mac
        assert!(!hub.on_motion(1900, 400, -5.0, 0.0));
        assert!(hub.on_motion(1925, 400, 25.0, 0.0));
        assert_eq!(rx.try_recv().unwrap(), Captured::Cross { display: "DISPLAY1".into(), side: Side::Right, x: 1919, y: 400 });
    }

    /// 本机开着的屏全都给了别的电脑：键鼠一动就交出去（交给显示这块屏的那台，引擎去找）；还有能用的屏就不会
    #[test]
    fn no_usable_screen_hands_the_keys_over() {
        let ds = vec![disp("4", 1280, 720, 0, 0, 2.0)];
        let v = Arc::new(Virtual::new(ds.clone()));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_displays(ds);
        *hub.displays_at.lock().unwrap() = None;
        assert!(!hub.on_motion(600, 300, 3.0, 0.0));
        hub.set_away(HashSet::from(["4".to_string()]));
        assert!(hub.on_motion(605, 300, 5.0, 0.0));
        assert!(hub.grabbed());
        assert_eq!(rx.try_recv().unwrap(), Captured::Stranded { display: "4".into(), x: 605, y: 300 });
        // 交不出去（引擎收回）：别每动一下都再试
        hub.release(None);
        assert!(!hub.on_motion(610, 300, 5.0, 0.0));
        assert!(rx.try_recv().is_err());
        // 还有一块能用的屏：照常挡回那块屏（不交出去）
        let two = vec![disp("4", 1280, 720, 0, 0, 2.0), disp("1", 1280, 720, -1280, 0, 2.0)];
        hub.set_displays(two);
        *hub.stranded_at.lock().unwrap() = None;
        hub.on_motion(620, 300, 5.0, 0.0);
        assert!(!hub.grabbed());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn engine_gone_gives_keys_back() {
        // 引擎出错退出后，钩子不能继续吞键鼠：立刻收回、恢复光标
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_zones(vec![Zone { display: "main".into(), side: Side::Right, from: 0, to: 1080, at: 1919, target_dev: "mac".into(), via: vec![] }]);
        assert!(hub.on_motion(1919, 500, 8.0, 0.0));
        assert!(hub.grabbed());
        drop(rx);
        assert!(!hub.on_key(0x04, true), "按键要还给本机");
        assert!(!hub.grabbed());
        assert!(!hub.on_motion(1000, 500, 3.0, 0.0));
    }

    #[test]
    fn game_setting_lets_the_edge_work_in_games() {
        let _g = GAME_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // 设置里开了「玩游戏时也能从屏边切走」：游戏在前台也照常交出
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        v.fullscreen.store(true, Ordering::Relaxed);
        assert_eq!(hub.game_holds(1919, 500), 4);
        assert!(!hub.may_leave(1919, 500), "别的电脑的键鼠在游戏里推屏边也不走");
        GAME_EDGE.store(true, Ordering::Relaxed);
        assert_eq!(hub.game_holds(1919, 500), 1);
        assert!(hub.may_leave(1919, 500));
        GAME_EDGE.store(false, Ordering::Relaxed);
    }

    #[test]
    fn fullscreen_app_keeps_keys_local() {
        let _g = GAME_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // 游戏里把光标推到屏边拖视角，不能把键鼠交给隔壁电脑
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_zones(vec![Zone { display: "main".into(), side: Side::Right, from: 0, to: 1080, at: 1919, target_dev: "pc2".into(), via: vec![] }]);
        v.fullscreen.store(true, Ordering::Relaxed);
        assert!(!hub.on_motion(1919, 500, 8.0, 0.0));
        assert!(!hub.grabbed());
        assert!(rx.try_recv().is_err());
        // 退出全屏后（缓存 0.5 秒过期）照常交出去
        v.fullscreen.store(false, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(550));
        assert!(hub.on_motion(1919, 500, 8.0, 0.0));
        assert!(hub.grabbed());
    }

    #[test]
    fn no_handoff_while_a_game_hides_or_locks_the_cursor() {
        let _g = GAME_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_zones(vec![Zone { display: "main".into(), side: Side::Right, from: 0, to: 1080, at: 1919, target_dev: "mac".into(), via: vec![] }]);
        v.cursor_locked.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!hub.on_motion(1919, 500, 8.0, 0.0), "游戏里不该交出去，事件照常给游戏");
        assert!(!hub.grabbed());
        v.cursor_locked.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(hub.on_motion(1919, 500, 8.0, 0.0));
        assert!(hub.grabbed());
    }

    #[test]
    fn no_handoff_right_after_the_screens_change() {
        let _g = GAME_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // 显示器插拔 / 唤醒时系统把光标挪到屏边：不能顺势把键鼠交出去
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_displays(vec![disp("main", 1920, 1080, 0, 0, 1.0)]);
        hub.set_zones(vec![Zone { display: "main".into(), side: Side::Right, from: 0, to: 1080, at: 1919, target_dev: "mac".into(), via: vec![] }]);
        hub.set_displays(vec![disp("main", 1920, 1080, 0, 0, 1.0), disp("pa279", 3840, 2160, 1920, 0, 1.5)]);
        assert!(!hub.on_motion(1919, 500, 8.0, 0.0));
        assert!(!hub.grabbed());
        *hub.displays_at.lock().unwrap() = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
        assert!(hub.on_motion(1919, 500, 8.0, 0.0));
    }

    #[test]
    fn emergency_stop_while_operating_from_the_big_view() {
        // 没交出键鼠（在大图上操作）时，Ctrl+Alt+Esc 只在「操作」期间被拦下
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0)]));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.on_key(keymap::L_CTRL, true);
        hub.on_key(keymap::L_ALT, true);
        assert!(!hub.on_key(keymap::ESC, true));
        hub.on_key(keymap::ESC, false);
        assert!(rx.try_recv().is_err());
        hub.set_esc_watch(true);
        assert!(hub.on_key(keymap::ESC, true));
        assert_eq!(rx.try_recv().unwrap(), Captured::Escape);
    }

    #[test]
    fn cursor_stays_out_of_away_display() {
        // 主屏右边接着一块屏，但它切到了别的电脑；主屏左边通往 Mac
        let v = Arc::new(Virtual::new(vec![disp("main", 1920, 1080, 0, 0, 1.0), disp("ext", 2560, 1440, 1920, 0, 1.0)]));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = Hub::new(v.clone(), tx);
        hub.set_zones(vec![Zone { display: "main".into(), side: Side::Left, from: 0, to: 1080, at: 0, target_dev: "mac".into(), via: vec![] }]);
        // 没标记时照常进右边的屏
        assert!(!hub.on_motion(1925, 500, 10.0, 0.0));
        hub.set_away(HashSet::from(["ext".to_string()]));
        assert_eq!(hub.usable_displays().len(), 1);
        // 标了之后被挡在主屏右边
        assert!(hub.on_motion(1925, 500, 10.0, 0.0));
        assert_eq!(v.cursor(), (1919, 500));
        assert!(!hub.grabbed());
        // 主屏内照常
        assert!(!hub.on_motion(1000, 500, 5.0, 0.0));
        // 主屏右边要是通往别的电脑，挡住的那一下就交出去
        hub.set_zones(vec![Zone { display: "main".into(), side: Side::Right, from: 0, to: 1080, at: 1919, target_dev: "pc2".into(), via: vec![] }]);
        assert!(hub.on_motion(1930, 300, 12.0, 0.0));
        assert!(hub.grabbed());
        assert_eq!(rx.try_recv().unwrap(), Captured::Cross { display: "main".into(), side: Side::Right, x: 1919, y: 300 });
    }

    #[test]
    fn injector_reports_push_once() {
        let v = Arc::new(Virtual::new(vec![disp("1", 1000, 800, 0, 0, 2.0)]));
        let ds = v.displays();
        let mut inj = Injector::new(v.clone());
        inj.enter(10, 400);
        assert_eq!(inj.motion(&ds, -2.0, 0.0), None); // 10 - 4 = 6
        assert_eq!(inj.pos(), (6, 400));
        let p = inj.motion(&ds, -10.0, 1.0).unwrap();
        assert_eq!(p, Push { display: "1".into(), side: Side::Left, x: 0, y: 402 });
        assert_eq!(inj.motion(&ds, -10.0, 0.0), None); // 只报一次
        inj.motion(&ds, 5.0, 0.0);
        assert!(inj.motion(&ds, -50.0, 0.0).is_some()); // 往回走过之后可以再报
        inj.key(0xE1, true);
        inj.button(0, true);
        inj.release_all();
        let log = v.log();
        assert!(log.contains(&Injected::Key { hid: 0xE1, down: false }));
        assert!(log.contains(&Injected::Button { b: 0, down: true }));
        assert!(log.contains(&Injected::Button { b: 0, down: false }));
    }
}
