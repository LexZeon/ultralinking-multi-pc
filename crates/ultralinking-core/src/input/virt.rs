//! 虚拟平台：没有真实键鼠，只把注入的事件记下来。用于自动化测试、性能测试和暂不支持的系统。

use super::{Hub, Platform};
use crate::geometry::Display;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// 切到某一路时调用（测试里模拟「显示器切过去，那台电脑有信号了」）
pub type OnSwitch = (String, u16, Box<dyn Fn() + Send + Sync>);

#[derive(Debug, Clone, PartialEq)]
pub enum Injected {
    Move { x: i32, y: i32 },
    Button { b: u8, down: bool },
    Wheel { dx: i32, dy: i32 },
    Key { hid: u16, down: bool },
    /// 输入法临时切英文 / 切回
    Ascii(bool),
    /// 系统拖放：在 (x, y) 放下了这些文件
    Dropped { paths: Vec<std::path::PathBuf>, x: i32, y: i32 },
}

type DragDone = Box<dyn FnOnce(bool) + Send>;

pub struct Virtual {
    pub displays: Mutex<Vec<Display>>,
    /// 每块屏的亮度；没有的屏不能调
    pub lights: Mutex<std::collections::HashMap<String, u16>>,
    cursor: Mutex<(i32, i32)>,
    log: Mutex<Vec<(Instant, Injected)>>,
    hub: Mutex<Option<Arc<Hub>>>,
    pub grabbed: Mutex<bool>,
    /// 测试里模拟用户在系统设置里关掉/打开权限
    pub trusted: std::sync::atomic::AtomicBool,
    /// 钩子装了没有、现在是否启用（测试「协同关着不耗性能」）
    pub hooks_active: std::sync::atomic::AtomicBool,
    /// 模拟前台程序藏起 / 锁住了光标（游戏）
    pub cursor_locked: std::sync::atomic::AtomicBool,
    /// 模拟「从桌面上摘掉」的屏
    detached: Mutex<Vec<Display>>,
    /// 显示器不在本机这一路（没信号）的屏：「全部扩展」也接不回来（12-17 TD 外星人）
    pub no_signal: Mutex<std::collections::HashSet<String>>,
    /// 模拟显示器的输入源（DDC/CI）：屏 id → 现在的输入源。测试里设
    pub inputs: Mutex<std::collections::HashMap<String, u16>>,
    /// 模拟显示器切过去后自己跳回别的输入（自动找信号源）：屏 id → (跳回哪一路, 还会跳几次)。切一次后下一次读就跳回
    pub bounce: Mutex<std::collections::HashMap<String, (u16, u32)>>,
    bounce_due: Mutex<std::collections::HashSet<String>>,
    /// 显示器电源状态（VCP 0xD6），测试用：没有 = 读不到
    pub powers: Mutex<std::collections::HashMap<String, u16>>,
    /// 问过显示器几次（DDC 读输入源）：测试看平时有没有勤问、打断显示器的菜单
    pub ddc_reads: std::sync::atomic::AtomicU64,
    /// 重新协商过几次（降一档再升回）
    pub relinks: std::sync::atomic::AtomicU64,
    /// 接下来这么多次读显示器输入读不到（像刚接回的屏系统还没准备好）
    pub ddc_mute: std::sync::atomic::AtomicU64,
    /// 模拟本机用什么接口接每块屏
    pub links: Mutex<std::collections::HashMap<String, crate::monitor::Link>>,
    /// 显示器的 DDC 能力字符串（按屏 id）
    pub caps: Mutex<std::collections::HashMap<String, String>>,
    /// 切到哪个输入源时，哪台别的电脑会接上（屏 id → [(编码, 回调)]）：测试里模拟「显示器切过去那台就启用」
    pub on_switch: Mutex<Vec<OnSwitch>>,
    /// 模拟前台有全屏程序（游戏）
    pub fullscreen: std::sync::atomic::AtomicBool,
    /// 系统眼里按着的鼠标键（位图）；None = 系统说不知道（button_down 返回 None）
    pub sys_buttons: Mutex<Option<u8>>,
    os: &'static str,
    /// 模拟系统光标比注入慢几拍：读到的是倒数第 N+1 次注入的位置
    pub cursor_lag: std::sync::atomic::AtomicUsize,
    moved: Mutex<std::collections::VecDeque<(i32, i32)>>,
    /// 模拟本机系统里正拖着这些文件（drag_probe 读一次就清掉）
    pub dragging: Mutex<Option<Vec<std::path::PathBuf>>>,
    /// 本机发起的系统拖放：左键按下开始，松开放下，Esc 取消
    /// 最近一次发起的拖放拖的是不是本机自己的原文件
    pub native_drag: std::sync::atomic::AtomicBool,
    source: Mutex<Option<(Vec<std::path::PathBuf>, DragDone, bool)>>,
    /// 模拟系统的显示器变化通知；display_events=false 时模拟不会通知的系统
    changed: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// 模拟接着但没启用的显示器；启用后挪进 displays
    pub idle: Mutex<Vec<Display>>,
    /// 测试用：接下来这么多次摘屏失败（像 Windows 正忙着改显示设置时那样）
    pub detach_fail: std::sync::atomic::AtomicU32,
    pub display_events: std::sync::atomic::AtomicBool,
    /// 模拟系统的睡眠通知
    sleep_cb: Mutex<Option<Arc<dyn Fn(bool) + Send + Sync>>>,
    /// 模拟本机多久没碰键鼠（毫秒）
    pub idle_time: std::sync::atomic::AtomicU64,
    /// 模拟锁屏状态（lock_screen 会把它设成 true）
    pub locked: std::sync::atomic::AtomicBool,
    /// 显示器遮罩：现在遮着哪些屏、在不在听 Shift+Esc；mask_key() 模拟真键盘按下它
    pub mask: Mutex<crate::mask::Want>,
    mask_key: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// 模拟这台遮不了（原因）
    pub mask_fail: Mutex<Option<&'static str>>,
    /// 保持唤醒现在有没有拿着
    pub awake: Arc<std::sync::atomic::AtomicBool>,
}

impl Virtual {
    pub fn new(displays: Vec<Display>) -> Virtual {
        let os = if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(target_os = "windows") {
            "windows"
        } else {
            "linux"
        };
        Virtual::with_os(displays, os)
    }

    /// 测试里模拟别的系统（比如 Mac 和 Windows 互控时 ⌘/Ctrl 对调）
    pub fn with_os(displays: Vec<Display>, os: &'static str) -> Virtual {
        Virtual {
            os,
            displays: Mutex::new(displays),
            cursor: Mutex::new((0, 0)),
            cursor_lag: std::sync::atomic::AtomicUsize::new(0),
            moved: Mutex::new(std::collections::VecDeque::new()),
            dragging: Mutex::new(None),
            native_drag: Default::default(),
            source: Mutex::new(None),
            log: Mutex::new(Vec::new()),
            hub: Mutex::new(None),
            trusted: std::sync::atomic::AtomicBool::new(true),
            hooks_active: std::sync::atomic::AtomicBool::new(false),
            grabbed: Mutex::new(false),
            cursor_locked: std::sync::atomic::AtomicBool::new(false),
            detached: Mutex::new(Vec::new()),
            no_signal: Mutex::default(),
            inputs: Mutex::new(std::collections::HashMap::new()),
            bounce: Mutex::default(),
            bounce_due: Mutex::default(),
            ddc_reads: Default::default(),
            relinks: Default::default(),
            lights: Default::default(),
            ddc_mute: Default::default(),
            powers: Default::default(),
            links: Mutex::default(),
            caps: Mutex::default(),
            on_switch: Mutex::default(),
            changed: Mutex::default(),
            idle: Mutex::default(),
            detach_fail: Default::default(),
            display_events: std::sync::atomic::AtomicBool::new(true),
            sleep_cb: Mutex::default(),
            mask: Mutex::default(),
            mask_key: Mutex::default(),
            mask_fail: Mutex::default(),
            fullscreen: std::sync::atomic::AtomicBool::new(false),
            sys_buttons: Mutex::new(None),
            idle_time: std::sync::atomic::AtomicU64::new(10 * 60 * 1000),
            locked: std::sync::atomic::AtomicBool::new(false),
            awake: Arc::default(),
        }
    }

    pub fn log(&self) -> Vec<Injected> {
        self.log.lock().unwrap().iter().map(|x| x.1.clone()).collect()
    }

    pub fn timed_log(&self) -> Vec<(Instant, Injected)> {
        self.log.lock().unwrap().clone()
    }

    pub fn ddc_reads(&self) -> u64 {
        self.ddc_reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 模拟本机真键盘按 Shift+Esc。没在听时返回 false（按键照常给程序）
    pub fn press_shift_esc(&self) -> bool {
        if !self.mask.lock().unwrap().watch {
            return false;
        }
        if let Some(f) = self.mask_key.lock().unwrap().as_ref() {
            f();
        }
        true
    }

    pub fn clear_log(&self) {
        self.log.lock().unwrap().clear();
    }

    /// 模拟系统发「马上要睡了」（true）/「醒了」（false）
    pub fn system_sleep(&self, asleep: bool) {
        let cb = self.sleep_cb.lock().unwrap().clone();
        if let Some(f) = cb {
            f(asleep);
        }
    }

    /// 换一套显示器，像真系统那样随后发「显示器变了」的通知
    pub fn set_displays(&self, d: Vec<Display>) {
        self.set_displays_quietly(d);
        self.notify_displays();
    }

    /// 换一套显示器，但系统不通知（只有轮询或复查能发现）
    pub fn set_displays_quietly(&self, d: Vec<Display>) {
        *self.displays.lock().unwrap() = d;
    }

    fn notify_displays(&self) {
        if self.display_events.load(std::sync::atomic::Ordering::Relaxed) {
            self.fire_displays_changed();
        }
    }

    /// 测试用：像系统那样通知「显示器变了」（要先 watch 开着）
    pub fn fire_displays_changed(&self) -> bool {
        match self.changed.lock().unwrap().clone() {
            Some(f) => {
                f();
                true
            }
            None => false,
        }
    }

    /// 测试用：模拟本机用户动鼠标
    pub fn hub(&self) -> Option<Arc<Hub>> {
        self.hub.lock().unwrap().clone()
    }

    pub fn set_cursor(&self, x: i32, y: i32) {
        *self.cursor.lock().unwrap() = (x, y);
    }

    fn push(&self, e: Injected) {
        self.log.lock().unwrap().push((Instant::now(), e));
    }
}

impl Platform for Virtual {
    fn os(&self) -> &'static str {
        self.os
    }
    fn fullscreen_at(&self, _x: i32, _y: i32) -> bool {
        self.fullscreen.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn displays(&self) -> Vec<Display> {
        self.displays.lock().unwrap().clone()
    }
    fn start(&self, hub: Arc<Hub>) -> Result<(), String> {
        *self.hub.lock().unwrap() = Some(hub);
        self.hooks_active.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    fn set_active(&self, on: bool) {
        self.hooks_active.store(on, std::sync::atomic::Ordering::Relaxed);
    }
    fn trusted(&self, _prompt: bool) -> bool {
        self.trusted.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn grab(&self, _x: i32, _y: i32) {
        *self.grabbed.lock().unwrap() = true;
    }
    fn ungrab(&self, warp: Option<(i32, i32)>) {
        *self.grabbed.lock().unwrap() = false;
        if let Some((x, y)) = warp {
            self.set_cursor(x, y);
        }
    }
    fn cursor(&self) -> (i32, i32) {
        let lag = self.cursor_lag.load(std::sync::atomic::Ordering::Relaxed);
        if lag > 0 {
            let m = self.moved.lock().unwrap();
            if let Some(old) = m.get(m.len().saturating_sub(1 + lag)) {
                return *old;
            }
        }
        *self.cursor.lock().unwrap()
    }
    fn warp(&self, x: i32, y: i32) {
        self.set_cursor(x, y);
    }
    fn button_down(&self, b: u8) -> Option<bool> {
        self.sys_buttons.lock().unwrap().map(|m| m & (1 << b) != 0)
    }
    fn edge_blocked(&self) -> bool {
        self.cursor_locked.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn can_detach(&self) -> bool {
        true
    }
    fn appear_is_operation(&self) -> bool {
        self.os() != "macos"
    }
    fn detach_displays(&self, ids: &[String]) -> Result<(), String> {
        if self.detach_fail.load(std::sync::atomic::Ordering::Relaxed) > 0 {
            self.detach_fail.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            return Err("SetDisplayConfig 87".into());
        }
        let mut ds = self.displays.lock().unwrap();
        if ds.iter().all(|d| ids.contains(&d.id)) {
            return Err("lastDisplay".into());
        }
        let (gone, keep): (Vec<Display>, Vec<Display>) = ds.drain(..).partition(|d| ids.contains(&d.id));
        *ds = keep;
        self.detached.lock().unwrap().extend(gone);
        self.notify_displays();
        Ok(())
    }
    fn backlight(&self, id: &str) -> Option<u16> {
        self.lights.lock().unwrap().get(id).copied()
    }
    fn set_backlight(&self, id: &str, level: u16) -> bool {
        self.lights.lock().unwrap().get_mut(id).map(|l| *l = level).is_some()
    }
    fn ddc_power(&self, id: &str) -> Option<u16> {
        if !self.displays.lock().unwrap().iter().any(|d| d.id == id) {
            return None;
        }
        self.powers.lock().unwrap().get(id).copied()
    }
    fn can_relink(&self) -> bool {
        true
    }
    fn relink_display(&self, _id: &str) -> bool {
        self.relinks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        true
    }

    fn ddc_input(&self, id: &str) -> Option<u16> {
        self.ddc_reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // 和真的一样：摘掉的屏够不着
        if !self.displays.lock().unwrap().iter().any(|d| d.id == id) {
            return None;
        }
        if self.ddc_mute.fetch_update(std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed, |n| n.checked_sub(1)).is_ok() {
            return None;
        }
        if self.bounce_due.lock().unwrap().remove(id) {
            if let Some((code, n)) = self.bounce.lock().unwrap().get_mut(id).filter(|(_, n)| *n > 0) {
                *n -= 1;
                self.inputs.lock().unwrap().insert(id.to_string(), *code);
            }
        }
        self.inputs.lock().unwrap().get(id).copied()
    }
    fn can_read_input(&self) -> bool {
        true
    }
    fn idle_monitors(&self) -> Vec<super::IdleMonitor> {
        self.idle.lock().unwrap().iter().map(|d| super::IdleMonitor { name: d.name.clone(), link: None }).collect()
    }
    fn enable_idle_monitors(&self) -> Result<(), String> {
        let dark = self.no_signal.lock().unwrap().clone();
        let mut idle = self.idle.lock().unwrap();
        let (back, stay): (Vec<Display>, Vec<Display>) = idle.drain(..).partition(|d| !dark.contains(&d.id));
        *idle = stay;
        drop(idle);
        self.displays.lock().unwrap().extend(back);
        self.notify_displays();
        Ok(())
    }
    fn watch_sleep(&self, changed: Arc<dyn Fn(bool) + Send + Sync>) {
        *self.sleep_cb.lock().unwrap() = Some(changed);
    }
    fn watch_displays(&self, changed: Arc<dyn Fn() + Send + Sync>) -> bool {
        *self.changed.lock().unwrap() = Some(changed);
        self.display_events.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn idle_ms(&self) -> Option<u64> {
        Some(self.idle_time.load(std::sync::atomic::Ordering::Relaxed))
    }
    fn screen_locked(&self) -> bool {
        self.locked.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn lock_screen(&self) -> bool {
        self.locked.store(true, std::sync::atomic::Ordering::Relaxed);
        true
    }
    fn set_mask(&self, want: crate::mask::Want, on_key: Box<dyn Fn() + Send + Sync>, fail: crate::mask::Fail) {
        if let Some(why) = self.mask_fail.lock().unwrap().filter(|_| !want.ids.is_empty()) {
            return fail(why);
        }
        *self.mask.lock().unwrap() = want;
        *self.mask_key.lock().unwrap() = Some(on_key);
    }
    fn keep_awake(&self) -> Option<Box<dyn std::any::Any + Send>> {
        struct Held(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Held {
            fn drop(&mut self) {
                self.0.store(false, std::sync::atomic::Ordering::Relaxed);
            }
        }
        self.awake.store(true, std::sync::atomic::Ordering::Relaxed);
        Some(Box::new(Held(self.awake.clone())))
    }
    fn monitor_link(&self, id: &str) -> Option<crate::monitor::Link> {
        self.links.lock().unwrap().get(id).copied()
    }
    fn ddc_capabilities(&self, id: &str) -> Option<String> {
        self.caps.lock().unwrap().get(id).cloned()
    }

    fn ddc_set_input(&self, id: &str, code: u16) -> bool {
        if !self.displays.lock().unwrap().iter().any(|d| d.id == id) {
            return false;
        }
        for (i, c, f) in self.on_switch.lock().unwrap().iter() {
            if i == id && *c == code {
                f();
            }
        }
        self.inputs.lock().unwrap().insert(id.to_string(), code);
        self.bounce_due.lock().unwrap().insert(id.to_string());
        true
    }
    fn restore_displays(&self) -> Result<(), String> {
        let dark = self.no_signal.lock().unwrap().clone();
        let back: Vec<Display> = {
            let mut det = self.detached.lock().unwrap();
            let (stay, back): (Vec<Display>, Vec<Display>) = det.drain(..).partition(|d| dark.contains(&d.id));
            *det = stay;
            back
        };
        // 和真的一样：已经启用着的屏（系统自己又启用了的）不会多出一份
        let mut ds = self.displays.lock().unwrap();
        for d in back {
            if !ds.iter().any(|x| x.id == d.id) {
                ds.push(d);
            }
        }
        drop(ds);
        self.notify_displays();
        Ok(())
    }
    fn inject_move(&self, x: i32, y: i32, _dx: i32, _dy: i32, _buttons: u8) {
        self.set_cursor(x, y);
        {
            let mut m = self.moved.lock().unwrap();
            if m.len() == 1024 {
                m.pop_front();
            }
            m.push_back((x, y));
        }
        self.push(Injected::Move { x, y });
    }
    fn inject_button(&self, b: u8, down: bool, _x: i32, _y: i32) {
        self.push(Injected::Button { b, down });
        if b == 0 {
            let mut src = self.source.lock().unwrap();
            if down {
                if let Some(s) = src.as_mut() {
                    s.2 = true;
                }
            } else if src.as_ref().is_some_and(|s| s.2) {
                let (paths, done, _) = src.take().unwrap();
                drop(src);
                let (x, y) = self.cursor();
                self.push(Injected::Dropped { paths, x, y });
                done(true);
            }
        }
    }
    fn drag_probe(&self) -> super::DragProbe {
        match self.dragging.lock().unwrap().take() {
            Some(p) => super::DragProbe::Drag(p),
            None => super::DragProbe::None,
        }
    }
    fn drag_source(&self, paths: Vec<std::path::PathBuf>, _x: i32, _y: i32, native: bool, done: DragDone) -> bool {
        self.native_drag.store(native, std::sync::atomic::Ordering::SeqCst);
        if let Some((_, old, _)) = self.source.lock().unwrap().replace((paths, done, false)) {
            old(false);
        }
        true
    }
    fn drag_cancel(&self) {
        let src = self.source.lock().unwrap().take();
        self.push(Injected::Button { b: 0, down: false });
        if let Some((_, done, _)) = src {
            done(false);
        }
    }
    fn inject_wheel(&self, dx: i32, dy: i32) {
        self.push(Injected::Wheel { dx, dy });
    }
    fn ascii_input(&self, on: bool) {
        self.push(Injected::Ascii(on));
    }
    fn inject_key(&self, hid: u16, down: bool, _held: &HashSet<u16>) {
        if hid == crate::keymap::ESC && down {
            let mut src = self.source.lock().unwrap();
            if src.as_ref().is_some_and(|s| s.2) {
                let (_, done, _) = src.take().unwrap();
                drop(src);
                done(false);
            }
        }
        self.push(Injected::Key { hid, down });
    }
}
