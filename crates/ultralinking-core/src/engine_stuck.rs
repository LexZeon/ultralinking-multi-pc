//! 鼠标键卡住了：系统一直以为某个鼠标键按着（比如两台电脑共用的鼠标/接收器丢了一个「松开」），
//! 指针能动、什么都点不了。协同开不开都看（只读系统按键状态，不装钩子、不拦任何输入）。
//!
//! 一个键在系统里连续按着超过 [`STUCK_AFTER`]（左键更久，长按拖东西很常见），又不是本软件替别的电脑按着的、
//! 也不是正在拖文件、前台不是全屏游戏，就算「好像卡住了」：记日志、提示一次（面板弹出来，「松开」按钮
//! 用键盘回车就能按）。只提示，不自己松开：真在长按的人不会被打断。
//! 松开 = 给系统补一个这个键的「松开」（和本机代别的电脑按键一样的注入方式）。急停 Ctrl+Alt+Esc 也会顺带松开。

use super::*;

/// 右键、中键按着多久算可能卡住
pub(super) const STUCK_AFTER: Duration = Duration::from_secs(10);
/// 左键（拖窗口、框选、画画常常长按）
pub(super) const STUCK_AFTER_LEFT: Duration = Duration::from_secs(30);

/// 测试用：不为 0 时左右中键都按这么多毫秒算卡住
pub static STUCK_TEST_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn after(b: u8) -> Duration {
    match STUCK_TEST_MS.load(std::sync::atomic::Ordering::Relaxed) {
        0 if b == 0 => STUCK_AFTER_LEFT,
        0 => STUCK_AFTER,
        ms => Duration::from_millis(ms),
    }
}

#[derive(Default)]
pub(super) struct Stuck {
    /// 每个键在系统里从什么时候起一直按着
    since: [Option<Instant>; 3],
    /// 已经提示过的键（同一次按着只提示一次）
    pub(super) told: Vec<u8>,
}

impl Engine {
    /// 每秒看一次系统里的鼠标键
    pub(super) fn stuck_tick(&mut self) {
        let now = Instant::now();
        let (x, y) = self.cfg.platform.cursor();
        // 键鼠在别的电脑上（钩子拦着本机按键，系统读数不准）、在等放下拖过来的文件：这时先不看，记下的也不动——
        // 不能当成「已经松开了」（提示一弹出光标过了屏边，提示就没了，键其实还卡着），回来再接着看
        if matches!(self.focus, Focus::Remote { .. }) || self.drag_holding() {
            return;
        }
        let mut newly = Vec::new();
        for b in 0..3u8 {
            let down = self.cfg.platform.button_down(b) == Some(true) && !self.injector.buttons_held().contains(&b);
            let slot = &mut self.stuck.since[b as usize];
            if !down {
                *slot = None;
                continue;
            }
            let since = *slot.get_or_insert(now);
            if now - since >= after(b) && !self.stuck.told.contains(&b) {
                newly.push(b);
            }
        }
        let held: Vec<u8> = (0..3u8).filter(|b| self.stuck.since[*b as usize].is_some()).collect();
        let before = self.stuck.told.len();
        self.stuck.told.retain(|b| held.contains(b));
        if !newly.is_empty() && !self.cfg.platform.edge_blocked() && !self.cfg.platform.fullscreen_at(x, y) {
            log::warn!("鼠标键 {newly:?} 在系统里一直按着（右/中键 {} 秒、左键 {} 秒以上），可能卡住了：提示用户松开", STUCK_AFTER.as_secs(), STUCK_AFTER_LEFT.as_secs());
            self.stuck.told.extend(newly);
            self.stuck.told.sort();
            self.notify(Notice::ButtonStuck { buttons: self.stuck.told.clone() });
            self.publish();
        } else if self.stuck.told.len() != before {
            if self.stuck.told.is_empty() {
                log::info!("卡住的鼠标键已经松开了");
            }
            self.notify(Notice::ButtonStuck { buttons: self.stuck.told.clone() });
            self.publish();
        }
    }

    /// 把系统里按着、又不是替别的电脑按着的鼠标键都松开。返回松开了哪些
    pub(super) fn release_stuck(&mut self, why: &str) -> Vec<u8> {
        let (x, y) = self.cfg.platform.cursor();
        let mine = self.injector.buttons_held();
        let mut done = Vec::new();
        for b in 0..3u8 {
            if self.cfg.platform.button_down(b) == Some(true) && !mine.contains(&b) {
                self.cfg.platform.inject_button(b, false, x, y);
                done.push(b);
            }
        }
        if !done.is_empty() {
            log::warn!("补发鼠标键 {done:?} 的松开（{why}）");
            self.hub.reconcile_buttons();
        }
        for b in 0..3 {
            self.stuck.since[b] = None;
        }
        if !self.stuck.told.is_empty() {
            self.stuck.told.clear();
            self.notify(Notice::ButtonStuck { buttons: vec![] });
        }
        self.publish();
        done
    }
}
