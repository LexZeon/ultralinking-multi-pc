//! 显示器遮罩：只让坐在屏幕前的人看到黑。电脑照常画、照常干活，截图、录屏、远程画面、AI 助手看到的都不变。
//!
//! - Windows：每块屏盖一个黑色置顶窗口，标成「不进截图」（WDA_EXCLUDEFROMCAPTURE，Windows 10 2004 起），鼠标穿透、不抢焦点。
//!   标不上就不盖（绝不能让截图也变黑）。不用放大镜接口的全屏颜色矩阵：在真系统上核对过，截图会跟着变黑。
//!   开始菜单、系统通知在更高的一层，普通置顶窗口盖不住，出现时会露出来。
//! - Mac：把那块屏的伽马表全设成 0。它在画面送出去的最后一步起作用，截图取的是之前的画面；光标、菜单栏、全屏程序都一起黑。
//!
//! 两边都是进程一退出（包括崩溃）系统自动收回，不改任何系统设置。
//! 关遮罩认真键盘的 Shift+Esc：只在有遮罩时才听键盘，别的程序（AI 助手）合成的、别的电脑送来的都不算。
//! 按下的那一刻遮罩自己的线程就把本机的露出来，不等引擎（引擎忙的时候人不能对着黑屏等）；引擎随后改状态、通知别的电脑。
//! 按键回调里只碰原子变量、放一条消息，不写盘、不等锁。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;

/// 有遮罩、在等 Shift+Esc
static WATCH: AtomicBool = AtomicBool::new(false);
/// Esc 按下时吞掉了：重复的按下和松开也要吞
static EATING: AtomicBool = AtomicBool::new(false);
/// 按了 Shift+Esc 的时刻（0 = 没有）：遮罩线程看到就马上露出来
static LIFT: AtomicU64 = AtomicU64::new(0);
/// 遮着时真键盘按了 Esc 却没算数：当时按着的修饰键 + 1（0 = 没有），遮罩线程写进日志
static MISSED: AtomicU64 = AtomicU64::new(0);
static ON_KEY: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// 按 Esc 时只按着 Shift（没有 Ctrl / Alt / Win）才算；急停 Ctrl+Alt+Esc、任务管理器 Ctrl+Shift+Esc 不受影响。
/// 返回 true = 吞掉这个按键
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn esc(down: bool, shift_only: bool) -> bool {
    if !down {
        return EATING.swap(false, Ordering::AcqRel);
    }
    if EATING.load(Ordering::Acquire) {
        return true; // 按住不放的重复
    }
    if !shift_only || !WATCH.load(Ordering::Acquire) {
        return false;
    }
    EATING.store(true, Ordering::Release);
    pressed();
    true
}

/// 真键盘按了 Shift+Esc
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn pressed() {
    LIFT.store(now_ms(), Ordering::Release);
    #[cfg(any(windows, target_os = "macos"))]
    sys::wake();
    if let Some(f) = ON_KEY.get() {
        f();
    }
}

/// 本程序里一直往前走的毫秒数，从 1 起
fn now_ms() -> u64 {
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

/// 遮罩线程：有没有还没处理的 Shift+Esc（取走）
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn take_lift() -> Option<u64> {
    Some(LIFT.swap(0, Ordering::AcqRel)).filter(|t| *t != 0)
}

/// 按着的修饰键（按下的时刻，0 = 没按）：Shift、Ctrl、Alt、Win，左右分开。
/// 太久以前按下的不算（松开的事件可能丢了，比如正好锁屏），不然 Shift+Esc 会一直不灵
#[cfg_attr(not(windows), allow(dead_code))]
struct Mods([AtomicU64; 8]);
#[cfg_attr(not(windows), allow(dead_code))]
static MODS: Mods = Mods([const { AtomicU64::new(0) }; 8]);
#[cfg_attr(not(windows), allow(dead_code))]
const MOD_STALE_MS: u64 = 10_000;

#[cfg_attr(not(windows), allow(dead_code))]
impl Mods {
    fn slot(vk: u32) -> Option<usize> {
        Some(match vk {
            0xA0 | 0x10 => 0,
            0xA1 => 1,
            0xA2 | 0x11 => 2,
            0xA3 => 3,
            0xA4 | 0x12 => 4,
            0xA5 => 5,
            0x5B => 6,
            0x5C => 7,
            _ => return None,
        })
    }
    fn held(&self, i: usize, now: u64) -> bool {
        let t = self.0[i].load(Ordering::Relaxed);
        t != 0 && now.saturating_sub(t) < MOD_STALE_MS
    }
    fn shift_only(&self, now: u64) -> bool {
        (self.held(0, now) || self.held(1, now)) && !(2..8).any(|i| self.held(i, now))
    }
    fn clear(&self) {
        self.0.iter().for_each(|m| m.store(0, Ordering::Relaxed));
    }
}

/// Windows 的键盘钩子（协同用的那个和遮罩自己的那个）收到按键时先问这里。injected = 别的程序合成的
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn win_key(vk: u32, down: bool, injected: bool, now: u64) -> bool {
    if injected || !(WATCH.load(Ordering::Acquire) || EATING.load(Ordering::Acquire)) {
        return false;
    }
    if let Some(i) = Mods::slot(vk) {
        MODS.0[i].store(if down { now.max(1) } else { 0 }, Ordering::Relaxed);
        return false; // 修饰键照常放行
    }
    if vk != 0x1B {
        return false;
    }
    let ok = MODS.shift_only(now);
    if down && !ok && WATCH.load(Ordering::Acquire) {
        MISSED.store(1 + (0..8).filter(|&i| MODS.held(i, now)).map(|i| 1u64 << i).sum::<u64>(), Ordering::Relaxed);
    }
    esc(down, ok)
}

/// 要遮住的屏（系统里的屏 id）；watch = 要不要听 Shift+Esc（别的电脑有遮罩时本机也听）
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Want {
    pub ids: Vec<String>,
    pub watch: bool,
}

/// 遮不了时给原因：oldSystem（系统太旧，遮了截图也会黑）/ permission（Mac 没给辅助功能，收不到 Shift+Esc）/ system
pub type Fail = std::sync::Arc<dyn Fn(&'static str) + Send + Sync>;

#[cfg(windows)]
#[path = "mask_win.rs"]
mod sys;
#[cfg(target_os = "macos")]
#[path = "mask_mac.rs"]
mod sys;

/// 照 want 遮（马上返回，在自己的线程里做）。on_key：真键盘按了 Shift+Esc（只认第一次给的那个）
#[cfg(any(windows, target_os = "macos"))]
pub fn set(want: Want, on_key: Box<dyn Fn() + Send + Sync>, fail: Fail) {
    let _ = ON_KEY.set(on_key);
    if want.watch && !WATCH.load(Ordering::Acquire) {
        MODS.clear();
    }
    WATCH.store(want.watch, Ordering::Release);
    sys::set(want, fail);
}

/// 协同用的事件监听收到按键时先问这里（两个监听谁排在前面都行）。true = 吞掉
#[cfg(target_os = "macos")]
pub(crate) fn mac_key(ty: u32, ev: *mut std::ffi::c_void) -> bool {
    unsafe { sys::tap_key(ty, ev) }
}

/// 本软件为了遮罩把系统光标藏起来了（不是前台的游戏藏的）
#[cfg(windows)]
pub(crate) fn cursor_hidden() -> bool {
    sys::CURSOR_HIDDEN.load(Ordering::Relaxed)
}

/// 这台电脑的遮罩可能不够黑的原因（诊断和提示用）：M5 Pro / Max 等芯片上系统收下伽马表却不生效（苹果已知问题 FB22273730），
/// 而且读回来还是对的，程序查不出来，只能提醒人看一眼
pub fn doubt() -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    return sys::gamma_doubtful().then_some("gamma");
    #[cfg(not(target_os = "macos"))]
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIFT: u32 = 0xA0;
    const CTRL: u32 = 0xA2;
    const ESC: u32 = 0x1B;

    /// 静态变量是全进程共用的，几种情况放在一个测试里按顺序走
    #[test]
    fn only_a_real_shift_esc_counts() {
        static HITS: AtomicU64 = AtomicU64::new(0);
        let _ = ON_KEY.set(Box::new(|| {
            HITS.fetch_add(1, Ordering::Relaxed);
            WATCH.store(false, Ordering::Release); // 引擎收到后会关掉
        }));
        let hits = || HITS.load(Ordering::Relaxed);
        // 没有遮罩：什么都不管
        assert!(!win_key(SHIFT, true, false, 1));
        assert!(!win_key(ESC, true, false, 2));
        WATCH.store(true, Ordering::Release);
        // 单按 Esc、Ctrl+Shift+Esc、合成的 Shift+Esc 都照常放行
        assert!(!win_key(ESC, true, false, 10) && !win_key(ESC, false, false, 11));
        win_key(SHIFT, true, false, 20);
        win_key(CTRL, true, false, 21);
        assert!(!win_key(ESC, true, false, 22));
        win_key(CTRL, false, false, 23);
        assert!(!win_key(ESC, true, true, 24));
        assert_eq!(hits(), 0);
        // 真的 Shift+Esc：按下、重复、松开都吞，Shift 放行，只算一次；吞完恢复原样
        assert!(win_key(ESC, true, false, 30));
        assert!(win_key(ESC, true, false, 60));
        assert!(take_lift().is_some() && take_lift().is_none()); // 遮罩线程不等引擎就能看到，重复的按下不再算
        assert!(!win_key(SHIFT, false, false, 70));
        assert!(win_key(ESC, false, false, 80));
        assert_eq!(hits(), 1);
        assert!(!win_key(ESC, true, false, 90) && !win_key(ESC, false, false, 91));
        // Ctrl 的松开丢了：过一会儿不再算它按着
        WATCH.store(true, Ordering::Release);
        win_key(CTRL, true, false, 100);
        win_key(SHIFT, true, false, 20_000);
        assert!(win_key(ESC, true, false, 20_001));
        assert!(win_key(ESC, false, false, 20_002));
        assert_eq!(hits(), 2);
    }
}
