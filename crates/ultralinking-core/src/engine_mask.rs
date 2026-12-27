//! 引擎里显示器遮罩那一部分（系统怎么遮见 mask.rs）。协同开不开都能用。
//!
//! 每台只管自己的屏：面板右键 → 发给那台（Msg::Mask），那台遮好后告诉所有电脑（Msg::Masked）。
//! 只要有一台遮着，每台都听真键盘的 Shift+Esc：在哪台的键盘上按，所有遮罩一起关（人醒了，摸到哪个键盘都行）。
//! 遮着时本机保持唤醒（engine_power.rs）、不自动重启更新（engine_update.rs）。
//! 遮着时背光压到最低（backlight.rs），露出时还回。
//! 本机锁屏时关掉遮罩：锁屏界面上收不到 Shift+Esc，黑着就没法输密码。

use super::*;
use crate::mask::Want as MaskWant;
use crate::proto::VERSION_MASK;

#[derive(Default)]
pub(super) struct MaskState {
    here: Vec<String>,
    peers: HashMap<String, Vec<String>>,
    /// 上次交给系统的
    applied: MaskWant,
    doubted: bool,
    /// 遮着时压低背光
    light: crate::backlight::Backlight,
}

impl MaskState {
    /// 上次遮着时被强杀，背光还压着：接着还回去
    pub(super) fn new(cfg: &Config) -> MaskState {
        MaskState { light: crate::backlight::Backlight::new(&cfg.platform, &cfg.dir), ..Default::default() }
    }
}

impl Engine {
    pub(super) fn mask_here(&self) -> Vec<String> {
        self.mask.here.clone()
    }

    pub(super) fn mask_peer(&self, peer: &str) -> Vec<String> {
        self.mask.peers.get(peer).cloned().unwrap_or_default()
    }

    pub(super) fn masked(&self, why: &str) -> Msg {
        Msg::Masked { displays: self.mask.here.clone(), why: why.into() }
    }

    /// 本机的人（面板、命令行）要遮哪台的哪块屏
    pub(super) fn mask_cmd(&mut self, dev: &str, display: String, on: bool) {
        if dev == self.me.id {
            return self.mask_set(&display, on, "local");
        }
        let ver = self.sessions.get(dev).and_then(|c| self.conns.get(c)).map(|c| c.version);
        let why = match ver {
            None => "offline",
            Some(v) if v < VERSION_MASK => "oldVersion",
            _ => {
                self.send(dev, Msg::Mask { display: Some(display), on });
                return;
            }
        };
        self.notify(Notice::MaskNote { name: self.name_of(dev), why: why.into() });
    }

    pub(super) fn mask_msg(&mut self, peer: &str, display: Option<String>, on: bool) {
        match display {
            Some(d) => self.mask_set(&d, on, peer),
            None => self.mask_clear("那边关的"),
        }
    }

    fn mask_set(&mut self, display: &str, on: bool, by: &str) {
        if on {
            if self.cfg.platform.screen_locked() {
                return self.mask_changed("locked");
            }
            if self.mask.here.iter().any(|d| d == display) || !self.me.displays.iter().any(|d| d.id == display) {
                return;
            }
            self.mask.here.push(display.into());
        } else {
            let n = self.mask.here.len();
            self.mask.here.retain(|d| d != display);
            if n == self.mask.here.len() {
                return;
            }
        }
        log::info!("遮罩：{display} {}（{}）", if on { "遮上" } else { "露出" }, if by == "local" { "本机" } else { by });
        // 伽马表在个别芯片上不起作用，程序查不出来：第一次开时提醒看一眼
        let doubt = crate::mask::doubt().filter(|_| on && !std::mem::replace(&mut self.mask.doubted, true));
        self.mask_changed(doubt.unwrap_or(""));
    }

    fn mask_clear(&mut self, why: &str) {
        if !self.mask.here.is_empty() {
            log::info!("遮罩：全部露出（{why}）");
            self.mask.here.clear();
            self.mask_changed("");
        }
    }

    /// 所有电脑的遮罩一起关
    pub(super) fn unmask_all(&mut self, why: &str) {
        self.broadcast(VERSION_MASK, Msg::Mask { display: None, on: false });
        self.mask_clear(why);
    }

    pub(super) fn mask_failed(&mut self, why: &'static str) {
        self.mask.here.clear();
        self.mask_changed(why);
    }

    pub(super) fn mask_locked(&mut self) {
        self.mask_clear("锁屏了");
    }

    pub(super) fn masked_msg(&mut self, peer: String, displays: Vec<String>, why: String) {
        let name = self.name_of(&peer);
        self.mask.peers.insert(peer, displays);
        self.mask_apply();
        self.notify(Notice::Devices);
        if !why.is_empty() {
            self.notify(Notice::MaskNote { name, why });
        }
    }

    pub(super) fn mask_lost(&mut self, peer: &str) {
        self.mask.peers.remove(peer);
        self.mask_apply();
    }

    fn mask_changed(&mut self, why: &str) {
        self.mask_apply();
        self.power_tick(); // 保持唤醒马上跟上
        self.broadcast(VERSION_MASK, self.masked(why));
        self.notify(Notice::Devices);
        if !why.is_empty() {
            self.notify(Notice::MaskNote { name: self.me.name.clone(), why: why.into() });
        }
    }

    fn mask_apply(&mut self) {
        let want = MaskWant { ids: self.mask.here.clone(), watch: !self.mask.here.is_empty() || self.mask.peers.values().any(|d| !d.is_empty()) };
        if want == self.mask.applied {
            return;
        }
        self.mask.applied = want.clone();
        let (key, bad) = (self.ev_tx.clone(), self.ev_tx.clone());
        self.cfg.platform.set_mask(
            want,
            Box::new(move || {
                let _ = key.send(Ev::Cmd(Cmd::Unmask));
            }),
            Arc::new(move |why| {
                let _ = bad.send(Ev::Cmd(Cmd::MaskFailed(why)));
            }),
        );
        // 遮不成会经 mask_failed 再到这里，背光跟着还回
        self.mask.light.want(&self.cfg.platform, &self.cfg.dir, &self.mask.here);
    }

    pub(super) fn mask_shutdown(&mut self) {
        self.mask.here.clear();
        self.mask.peers.clear();
        self.mask_apply();
        self.mask.light.quit();
    }
}
