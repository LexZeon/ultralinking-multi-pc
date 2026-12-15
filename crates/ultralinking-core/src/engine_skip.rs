//! 引擎里「暂时不在的电脑被跳过」那一部分：像拔掉一块显示器一样。
//!
//! 排列里某台电脑暂时用不了时，光标不再推进它（进去了也操作不了），而是穿过它，接到同一方向上紧挨着它的下一台
//! （几何见 [`crate::geometry::World::routes`]）。它回来后原来的排列自动恢复，什么都不用改。
//!
//! 「暂时用不了」包括：
//! - 断线：关机、睡着、软件退出、断网、换 Wi-Fi（连接没了，本来就知道）
//! - 锁着屏：锁屏界面接不了别的电脑送去的键鼠，要在那台自己的键盘上输密码（Presence::Locked）
//! - 马上要睡眠：系统发通知后几秒连接才断，先跳过，不让光标掉进去（Presence::Asleep，Windows）
//! - 没法被操控：Mac 没给辅助功能权限、键鼠钩子没装上（Presence::NoControl；旧版本对端看它同步来的权限）
//!
//! 光标或键盘正在那台上时它变得不在：键鼠回到本机原来离开的位置。热键、总览「操控」这些明确指定那台的不拦。
//! 每台电脑自己判断自己并告诉其他电脑（协议 16），变了立刻说，连上时说一次。

use super::*;
use crate::proto::{Presence, VERSION_PRESENCE};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

#[derive(Default)]
pub struct SkipState {
    /// 各台电脑最近说的状态（没说过 = Here）
    peers: HashMap<String, Presence>,
    /// 本机上一次说出去的
    said: Option<Presence>,
    /// 系统说马上要睡了（醒来清掉）
    sleeping: Arc<AtomicBool>,
    watching: bool,
}

impl Engine {
    /// 本机现在的状态
    fn my_presence(&self) -> Presence {
        if self.skip.sleeping.load(Relaxed) {
            Presence::Asleep
        } else if self.power_locked() {
            Presence::Locked
        } else if self.collab && !(self.input_ok && self.permission) {
            Presence::NoControl
        } else {
            Presence::Here
        }
    }

    /// 那台电脑现在为什么不能用（None = 能用）：offline / locked / asleep / noControl
    pub(super) fn absent(&self, id: &str) -> Option<&'static str> {
        if id == self.me.id {
            return None;
        }
        if !self.sessions.contains_key(id) {
            return Some("offline");
        }
        match self.skip.peers.get(id) {
            Some(Presence::Locked) => return Some("locked"),
            Some(Presence::Asleep) => return Some("asleep"),
            Some(Presence::NoControl) => return Some("noControl"),
            _ => {}
        }
        // 旧版本对端不说 Presence：看它同步来的权限（Mac 辅助功能）
        if self.peer_perms.get(id).is_some_and(|v| v.iter().any(|p| p.required && !p.ok())) {
            return Some("noControl");
        }
        None
    }

    /// 光标能推过去的电脑
    pub(super) fn available(&self, id: &str) -> bool {
        self.absent(id).is_none()
    }

    /// 每秒一次（和保持唤醒一起），以及权限、钩子、睡眠变了的时候：本机状态变了就告诉所有电脑
    pub(super) fn skip_tick(&mut self) {
        if !self.skip.watching {
            self.skip.watching = true;
            let tx = self.ev_tx.clone();
            let flag = self.skip.sleeping.clone();
            self.cfg.platform.watch_sleep(Arc::new(move |asleep| {
                flag.store(asleep, Relaxed);
                let _ = tx.send(Ev::Cmd(Cmd::SkipTick));
            }));
        }
        let now = self.my_presence();
        if self.skip.said == Some(now) {
            return;
        }
        if self.skip.said.is_some() || now != Presence::Here {
            log::info!("本机状态：{now:?}，告诉其他电脑");
        }
        self.skip.said = Some(now);
        self.broadcast(VERSION_PRESENCE, Msg::Presence(now));
    }

    /// 刚连上的电脑：说一声本机现在的状态（正常的也说，对方可能还记着上次的「锁着」）
    pub(super) fn skip_hello(&self, conn: &Conn) {
        if conn.version >= VERSION_PRESENCE {
            let _ = conn.tx.send(Msg::Presence(self.skip.said.unwrap_or_else(|| self.my_presence())));
        }
    }

    pub(super) fn presence_msg(&mut self, peer: String, p: Presence) {
        let was = self.absent(&peer);
        if p == Presence::Here {
            self.skip.peers.remove(&peer);
        } else {
            self.skip.peers.insert(peer.clone(), p);
        }
        if self.absent(&peer) != was {
            self.availability_changed(&peer);
        }
    }

    pub(super) fn skip_lost(&mut self, peer: &str) {
        self.skip.peers.remove(peer);
    }

    /// 某台电脑能不能用变了（锁屏/解锁、睡了/醒了、权限没了/有了）：重算本机的边；
    /// 键鼠正在那台上而它不能用了：回到本机离开时的位置
    pub(super) fn availability_changed(&mut self, peer: &str) {
        let why = self.absent(peer);
        log::info!("{}：{}", self.name_of(peer), why.map(|w| format!("暂时不能用（{w}），光标跳过它")).unwrap_or_else(|| "回来了，排列恢复原样".into()));
        if why.is_some() {
            if self.kb_to.as_deref() == Some(peer) {
                self.kb_back();
            }
            if let Focus::Remote { peer: p, exit, .. } = &self.focus {
                if p == peer {
                    let exit = *exit;
                    self.release_local(Some(exit), "peerAway");
                }
            }
        }
        self.refresh_zones();
        self.notify(Notice::Devices);
        self.publish();
    }

    /// 给 status：哪些电脑被跳过、为什么
    pub(super) fn skip_status(&self) -> serde_json::Value {
        let mut v: Vec<serde_json::Value> = self
            .trusted
            .keys()
            .filter_map(|id| self.absent(id).map(|why| serde_json::json!({ "id": id, "name": self.name_of(id), "why": why })))
            .collect();
        v.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        serde_json::json!({ "me": format!("{:?}", self.my_presence()), "skipped": v })
    }
}
