//! 引擎里保持唤醒、一起锁屏那一部分。系统接口见 [`crate::power`]。
//!
//! 保持唤醒：协同开着时，每台电脑在有人用它（最近 1 分钟内有真的键鼠操作，或者本机键鼠正在操作别的电脑）
//! 时每 20 秒告诉其他电脑一声（Power::Active）。收到的电脑在 3 分钟内拿着「别因闲置关屏、睡眠」，
//! 所以你在一台上干活，旁边几台不会黑屏、睡着、闲置锁屏；你停下后几分钟它们照常按自己的设置休息。
//! 只拦闲置：自己点睡眠、合盖、锁屏照常生效。锁着屏的电脑不拿（锁屏界面没必要一直亮着）。
//! 共用偏好 keepAwake（默认开）可以关掉。
//!
//! 一起锁屏（共用偏好 lockTogether，默认关）：你锁了正在用的这台，其他电脑跟着锁。
//! 只有「锁之前有人在用这台」才算你锁的：没人用时因为闲置自己锁的，不连带别的电脑（不然你在旁边那台上打字时会被锁掉）。
//! 被别的电脑带着锁上的，不再往外传。只锁不解：解锁照常在每台上输密码。

use super::*;
use crate::proto::{PowerMsg, VERSION_POWER};

/// 本机多久内有过键鼠操作算「有人在用」
const ACTIVE_WITHIN: Duration = Duration::from_secs(60);
/// 有人在用时多久告诉别的电脑一次
const SAY_EVERY: Duration = Duration::from_secs(20);
/// 别的电脑说有人在用之后，本机保持唤醒多久
const HOLD_FOR: Duration = Duration::from_secs(180);
/// 锁屏前这么久内有过操作，才算是人锁的
const LOCK_BY_USER: Duration = Duration::from_secs(120);
/// 被别的电脑带着锁上之后这么久内本机的锁屏不往外传
const LOCK_ECHO: Duration = Duration::from_secs(10);

/// 锁屏状态和闲置时间在单独的线程里每秒读一次：Mac 上锁着屏时读一次要十几毫秒，不能卡住引擎主循环（键鼠排在它后面）
struct Probe {
    locked: std::sync::atomic::AtomicBool,
    /// 毫秒；u64::MAX = 不知道
    idle: std::sync::atomic::AtomicU64,
}

impl Probe {
    fn start(platform: Arc<dyn Platform>) -> Arc<Probe> {
        use std::sync::atomic::Ordering::Relaxed;
        let p = Arc::new(Probe { locked: platform.screen_locked().into(), idle: platform.idle_ms().unwrap_or(u64::MAX).into() });
        let weak = Arc::downgrade(&p);
        let _ = std::thread::Builder::new().name("ulpc-power".into()).spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            let Some(p) = weak.upgrade() else { return };
            p.locked.store(platform.screen_locked(), Relaxed);
            p.idle.store(platform.idle_ms().unwrap_or(u64::MAX), Relaxed);
        });
        p
    }
}

#[derive(Default)]
pub struct PowerState {
    probe: Option<Arc<Probe>>,
    /// 拿着的保持唤醒（丢掉就放开）
    awake: Option<Box<dyn std::any::Any + Send>>,
    /// 各台电脑最近一次说「有人在用」
    peer_active: HashMap<String, Instant>,
    said: Option<Instant>,
    /// 本机钩子最近一次截到要送去别的电脑的真键鼠
    local_input: Option<Instant>,
    locked: bool,
    /// 上一次看时本机多久没操作（锁屏那一刻判断是不是人锁的）
    last_idle: Option<Duration>,
    lock_from_peer: Option<Instant>,
}

impl Engine {
    fn pref_bool(&self, key: &str, default: bool) -> bool {
        self.prefs.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
    }

    /// 本机键鼠正被截下来送去别的电脑
    pub(super) fn power_input(&mut self) {
        self.power.local_input = Some(Instant::now());
    }

    fn local_idle(&self, sys: Option<u64>) -> Duration {
        let sys = sys.map(Duration::from_millis);
        let hook = self.power.local_input.map(|t| t.elapsed());
        match (sys, hook) {
            (Some(a), Some(b)) => a.min(b),
            (a, b) => a.or(b).unwrap_or(Duration::MAX),
        }
    }

    /// 每秒一次
    pub(super) fn power_tick(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        let now = Instant::now();
        let probe = self.power.probe.get_or_insert_with(|| Probe::start(self.cfg.platform.clone())).clone();
        let locked = probe.locked.load(Relaxed);
        let idle = self.local_idle(Some(probe.idle.load(Relaxed)).filter(|&v| v != u64::MAX));
        if locked && !self.power.locked {
            let by_user = self.power.last_idle.is_some_and(|d| d < LOCK_BY_USER);
            let echo = self.power.lock_from_peer.is_some_and(|t| t.elapsed() < LOCK_ECHO);
            log::info!("本机锁屏了（锁前 {:?} 没操作，{}）", self.power.last_idle, if echo { "跟着别的电脑锁的" } else if by_user { "人锁的" } else { "闲置锁的" });
            if self.collab && by_user && !echo && self.pref_bool("lockTogether", false) {
                self.broadcast(VERSION_POWER, Msg::Power(PowerMsg::Lock));
            }
        }
        if !locked && self.power.locked {
            log::info!("本机解锁了");
        }
        if locked && !self.power.locked {
            self.mask_locked();
        }
        self.power.locked = locked;
        self.power.last_idle = (!locked).then_some(idle);

        // 告诉别的电脑：有人在用这台
        let using = self.collab && !locked && idle < ACTIVE_WITHIN && !self.sessions.is_empty();
        if using && self.power.said.is_none_or(|t| t.elapsed() >= SAY_EVERY) {
            self.power.said = Some(now);
            self.broadcast(VERSION_POWER, Msg::Power(PowerMsg::Active));
        } else if !using {
            self.power.said = None;
        }

        // 别的电脑上有人在用：本机保持唤醒
        self.power.peer_active.retain(|p, t| t.elapsed() < HOLD_FOR && self.sessions.contains_key(p));
        // 本机遮着屏：电脑要接着干活，显示器不能睡
        let masked = !self.mask_here().is_empty();
        let want = !locked && (masked || self.collab && self.pref_bool("keepAwake", true) && !self.power.peer_active.is_empty());
        if want && self.power.awake.is_none() {
            self.power.awake = self.cfg.platform.keep_awake();
            log::info!("保持唤醒：{}（{}{} 那边有人在用）", if self.power.awake.is_some() { "拿着" } else { "拿不到" }, if masked { "本机遮着屏；" } else { "" }, self.power.peer_active.keys().map(|p| self.name_of(p)).collect::<Vec<_>>().join("、"));
            self.publish();
        } else if !want && self.power.awake.is_some() {
            self.power.awake = None;
            log::info!("保持唤醒：放开");
            self.publish();
        }
    }

    /// 本机多久没人动键鼠（系统闲置时间和钩子截到的真键鼠取近的那个）
    pub(super) fn power_idle(&self) -> Duration {
        self.local_idle(self.cfg.platform.idle_ms())
    }

    /// 那台电脑上最近有人在用（它说过「有人在用」，还没过期）
    pub(super) fn power_peer_active(&self, peer: &str) -> bool {
        self.power.peer_active.get(peer).is_some_and(|t| t.elapsed() < HOLD_FOR)
    }

    /// 本机锁着屏（上一次每秒检查的结果）
    pub(super) fn power_locked(&self) -> bool {
        self.power.locked
    }

    /// 本机此刻算不算有人在用（上一次每秒检查的结果）
    pub(super) fn power_using(&self) -> bool {
        self.power.said.is_some()
    }

    pub(super) fn power_msg(&mut self, peer: String, m: PowerMsg) {
        if !self.collab {
            return;
        }
        match m {
            PowerMsg::Active => {
                let fresh = !self.power.peer_active.contains_key(&peer);
                self.power.peer_active.insert(peer, Instant::now());
                if fresh {
                    // 马上拿，不等下一秒
                    self.power_tick();
                }
            }
            PowerMsg::Lock => {
                if !self.pref_bool("lockTogether", false) || self.power.locked {
                    return;
                }
                log::info!("{} 锁屏了，本机一起锁", self.name_of(&peer));
                self.power.lock_from_peer = Some(Instant::now());
                if !self.cfg.platform.lock_screen() {
                    log::warn!("锁屏失败");
                }
            }
        }
    }

    pub(super) fn power_lost(&mut self, peer: &str) {
        self.power.peer_active.remove(peer);
    }

    pub(super) fn power_shutdown(&mut self) {
        self.power.awake = None;
    }

    /// 给 status：拿着没有、因为谁、本机锁着没有
    pub(super) fn power_status(&self) -> serde_json::Value {
        serde_json::json!({
            "keepAwake": self.power.awake.is_some(),
            "usedOn": self.power.peer_active.keys().map(|p| self.name_of(p)).collect::<Vec<_>>(),
            "locked": self.power.locked,
            "idleMs": self.power.last_idle.map(|d| d.as_millis() as u64),
        })
    }
}
