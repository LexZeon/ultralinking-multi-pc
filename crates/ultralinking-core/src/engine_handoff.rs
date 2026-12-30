//! 引擎里键鼠归属那一部分：鼠标交出 / 收回、键盘跟着点击走、被别的电脑控制、热键切电脑、锁光标、找光标、交出后的自检。
//! 归属只经 set_focus / set_kb / set_controlled 改，每次记原因（status.handoffs）。

use super::*;

impl Engine {
    /// 被控方：别的电脑来接管本机键鼠，光标放到 (x, y)
    pub(super) fn accept_control(&mut self, peer: &str, x: i32, y: i32) {
        if !self.collab || !self.input_ok {
            self.send(peer, Msg::Reject);
            return;
        }
        // 重新接管时锁的状态由控制方随后再说（Lock 跟在 Enter 后面）
        self.lock_from = None;
        self.in_gate.reset();
        let on: Option<Display> = self.hub.usable_displays().into_iter().find(|d| d.contains(x, y));
        if let Some(d) = &on {
            self.in_gate.landed(d, x, y, Instant::now());
        }
        log::info!("{peer} 开始控制本机（进来在 {x},{y}，{}）", on.map(|d| format!("在 {} 上", d.id)).unwrap_or_else(|| "不在能用的屏上".into()));
        if let Some(old) = self.set_controlled(Some(peer.to_string()), "enter") {
            if old != peer {
                self.injector.release_all();
                self.send(&old, Msg::Reject);
            }
        }
        // 自己正在控制别人时被接管：先把自己的键鼠收回来。只交出去的键盘也回来：指针到了这台，这台的键盘就该打在这台
        if !matches!(self.focus, Focus::Local) {
            self.release_local(None, "controlledByOther");
        }
        self.kb_back();
        self.injector.enter(x, y);
        self.clip_poll();
        let name = self.name_of(peer);
        self.notify(Notice::ControlledBy { dev: Some(peer.to_string()), name: Some(name) });
    }

    // —— 键盘跟着最后一次点击走 ——
    // 规则只有一条：键盘打在「最后一次真的点击发生的那台电脑」上，不管那一下是哪只鼠标点的。
    // - 一台电脑上发生了点击（本机鼠标点本机，或者别的电脑的鼠标过来点的）：这台自己的键盘回到本机，
    //   并告诉所有连着的电脑（PointerHere）
    // - 收到 PointerHere 的电脑：自己的鼠标在本机（没交出去）时，键盘跟过去（KeyboardHere + Key）；
    //   自己的鼠标正在别的电脑上时，键盘跟着鼠标走，不动
    // - 只交键盘不占用对方的「被控制」：对方身上正在动的别的鼠标不受影响
    // AI 的点击不算（不该把人的键盘拉走）

    /// 本机物理鼠标在本机点了一下
    pub(super) fn on_local_click(&mut self) {
        self.drag_none = false;
        if matches!(self.focus, Focus::Local) {
            self.clicked_here();
        }
    }

    /// 本机上刚有一次真的点击：本机键盘回本机，告诉别的电脑
    pub(super) fn clicked_here(&mut self) {
        if !self.collab {
            return;
        }
        self.kb_back();
        if self.click_said.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        self.click_said = Some(Instant::now());
        for peer in self.kb_peers() {
            self.send(&peer, Msg::PointerHere);
        }
    }

    /// 连着、认 PointerHere 的电脑（不限于排列里挨着的：键盘可以跟到任何一台被点过的电脑）
    pub(super) fn kb_peers(&self) -> Vec<String> {
        let mut v: Vec<String> = self.sessions.keys().filter(|d| self.peer_version(d).is_some_and(|v| v >= VERSION_KB_FOLLOW)).cloned().collect();
        v.sort();
        v
    }

    /// 那台刚被点过：本机鼠标在本机时，本机键盘跟过去（本机鼠标不动）
    pub(super) fn on_pointer_here(&mut self, peer: &str) {
        if !self.collab || !self.input_ok || !matches!(self.focus, Focus::Local) || self.kb_to.as_deref() == Some(peer) {
            return;
        }
        // 总览里正在「操作」那台：按键由面板转过去，不另外跟
        if self.view_ctl.as_deref() == Some(peer) {
            return;
        }
        self.kb_back();
        let legacy = self.peer_version(peer).is_none_or(|v| v < VERSION_KB_ONLY);
        if !self.send(peer, if legacy { Msg::EnterHere } else { Msg::KeyboardHere }) {
            return;
        }
        self.set_kb(Some(peer.to_string()), "clickedThere");
        self.hub.set_kb_follow(true);
        let name = self.name_of(peer);
        self.notify(Notice::Keyboard { dev: Some(peer.to_string()), name: Some(name) });
    }

    /// 别的电脑只把键盘交过来了 / 收回去了
    pub(super) fn on_keyboard_from(&mut self, peer: &str, on: bool) {
        if on {
            if self.collab && self.input_ok {
                self.kb_from.entry(peer.to_string()).or_default();
                self.clip_poll();
            }
        } else {
            self.drop_kb_from(peer);
        }
    }

    /// 别的电脑的键盘按了一个键：Mac 和 Windows 之间 ⌘/Ctrl 对调（复制粘贴同一个手势）。
    /// Mac 键盘操作 Windows 时 Win 键：Mac 的 Control = Win（Control+P 投屏、Control+D 桌面……），
    /// 单按一下 ⌘ = 按一下 Win（开始菜单）。Win+L 系统不让模拟，直接锁屏
    pub(super) fn peer_key(&mut self, peer: &str, other_os: &str, raw: u16, down: bool) {
        let swap = other_os != self.me.os && (other_os == "macos" || self.me.os == "macos");
        let hid = if swap { keymap::swap_cmd_ctrl(raw) } else { raw };
        if !down && !self.injector.holds(hid) {
            return; // 没按着的不松（换线路后补发的松开；不能被当成单按 ⌘ 去开开始菜单）
        }
        let mac_on_win = other_os == "macos" && self.me.os == "windows";
        let is_cmd = raw == keymap::L_GUI || raw == keymap::R_GUI;
        if mac_on_win {
            if down {
                self.cmd_tap = if is_cmd { Some(raw) } else { None };
            }
            if down && hid == keymap::L_KEY && (self.injector.holds(keymap::L_GUI) || self.injector.holds(keymap::R_GUI)) {
                log::info!("Win+L：锁屏");
                self.cfg.platform.lock_screen();
                return;
            }
        }
        if let Some(held) = self.kb_from.get_mut(peer) {
            if down {
                held.insert(hid);
            } else {
                held.remove(&hid);
            }
        }
        self.injector.key(hid, down);
        if mac_on_win && !down && is_cmd && self.cmd_tap.take() == Some(raw) {
            self.injector.key(keymap::L_GUI, true);
            self.injector.key(keymap::L_GUI, false);
        }
    }

    /// 那台不再只把键盘交给本机：松开它按着、还没抬起的键（只它的）
    pub(super) fn drop_kb_from(&mut self, peer: &str) {
        if self.kb_from.contains_key(peer) {
            self.clip_poll_leaving(); // 键盘走之前：刚复制的也带走
        }
        if let Some(held) = self.kb_from.remove(peer) {
            for hid in held {
                self.injector.key(hid, false);
            }
        }
    }

    /// 状态自检（每 0.25 秒，只在键鼠交出去时做事）：显示「在别的电脑上」，但本机光标其实在本机动了，
    /// 或者钩子已经不拦了，就收回来，状态、键盘、对方的提示一起回到本机，不卡在错的那台上
    pub(super) fn check_handoff(&mut self) {
        let Focus::Remote { since, park, .. } = &self.focus else { return };
        let (since, park) = (*since, *park);
        if !self.hub.grabbed() {
            log::warn!("显示键鼠在别的电脑上，但本机已经不拦键鼠了：收回");
            self.release_local(None, "hookLost");
            return;
        }
        let c = self.cfg.platform.cursor();
        // 屏刚变过（插拔、摘 / 接屏、分辨率）：系统自己会挪光标，不是人在本机动鼠标。重新停好，不收回
        // （交出去之前很久的变化不算，比如刚启动时第一次读到屏）
        let from = since.checked_sub(Duration::from_millis(500)).unwrap_or(since);
        let recent = |t: Instant| t.elapsed() < Duration::from_secs(3) && t >= from;
        let settling = self.display_change.is_some_and(|(_, t)| recent(t)) || self.display_event_at.is_some_and(recent) || self.parked.busy();
        if settling {
            if park.is_some_and(|p| p != c) {
                log::info!("键鼠交出期间屏变了，光标被系统从 {park:?} 挪到 {c:?}：重新停好");
                self.cfg.platform.grab(c.0, c.1);
                self.set_park(None);
            }
            return;
        }
        // 钩子当场冻住过本机光标（Mac 上系统把鼠标重新关联了）：键鼠一直在给别的电脑，换个停放点就好
        let drifts = crate::input::GRAB_DRIFTS.load(std::sync::atomic::Ordering::Relaxed);
        if drifts != self.drifts_seen {
            self.drifts_seen = drifts;
            log::warn!("交出期间本机光标被系统放开、已当场冻住（第 {drifts} 次）");
            self.set_park(Some(c));
            return;
        }
        match park {
            None => self.set_park(Some(c)),
            Some(p) if (c.0 - p.0).abs() > 40 || (c.1 - p.1).abs() > 40 => {
                log::warn!("键鼠交出去了，本机光标却从 {p:?} 动到了 {c:?}：本机鼠标在本机用，收回");
                crate::input::note_edge(5);
                self.release_local(None, "localMouseMoved");
            }
            _ => {}
        }
    }

    pub(super) fn set_park(&mut self, to: Option<(i32, i32)>) {
        if let Focus::Remote { park, .. } = &mut self.focus {
            *park = to;
        }
    }

    /// 键鼠归属唯一的改法：鼠标交给哪台 / 收回本机。记下原因（status.handoffs、日志）。副作用（钩子、通知、发消息）由调用方做
    pub(super) fn set_focus(&mut self, to: Focus, why: &'static str) -> Focus {
        let peer = match &to {
            Focus::Remote { peer, .. } => Some(peer.clone()),
            Focus::Local => None,
        };
        log::info!("键鼠归属：鼠标 → {}（{why}）", peer.as_deref().unwrap_or("本机"));
        self.note_hand("mouse", peer, why);
        std::mem::replace(&mut self.focus, to)
    }

    /// 只交键盘：跟去哪台 / 回本机。和 set_focus 一样记原因
    pub(super) fn set_kb(&mut self, to: Option<String>, why: &'static str) -> Option<String> {
        if to == self.kb_to {
            return to;
        }
        log::info!("键鼠归属：键盘 → {}（{why}）", to.as_deref().unwrap_or("本机"));
        self.note_hand("keyboard", to.clone(), why);
        std::mem::replace(&mut self.kb_to, to)
    }

    /// 别的电脑来控制本机 / 不控制了。和 set_focus 一样记原因；返回之前是谁
    pub(super) fn set_controlled(&mut self, by: Option<String>, why: &'static str) -> Option<String> {
        if by != self.controlled_by {
            log::info!("键鼠归属：本机被 {} 控制（{why}）", by.as_deref().unwrap_or("没有电脑"));
            self.note_hand("controlledBy", by.clone(), why);
        }
        std::mem::replace(&mut self.controlled_by, by)
    }

    pub(super) fn note_hand(&mut self, what: &'static str, to: Option<String>, why: &'static str) {
        self.hands.push_back(Hand { at: std::time::SystemTime::now(), what, to, why });
        while self.hands.len() > 30 {
            self.hands.pop_front();
        }
    }

    pub(super) fn hands_json(&self) -> serde_json::Value {
        let ms = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        self.hands.iter().map(|h| serde_json::json!({ "at": ms(h.at), "what": h.what, "to": h.to, "why": h.why })).collect()
    }

    /// 只交出去的键盘收回本机
    pub(super) fn kb_back(&mut self) {
        if self.kb_to.is_none() {
            return;
        }
        let Some(p) = self.set_kb(None, "back") else { return };
        self.hub.set_kb_follow(false);
        let legacy = self.peer_version(&p).is_none_or(|v| v < VERSION_KB_ONLY);
        self.send(&p, if legacy { Msg::Release } else { Msg::KeyboardGone });
        self.notify(Notice::Keyboard { dev: None, name: None });
    }

    /// 键鼠直接跳到那台（地图总览「操控」、热键），不管挨不挨着
    pub(super) fn cmd_take_control(&mut self, id: String) {
        if !self.collab || !self.input_ok || !self.sessions.contains_key(&id) {
            return;
        }
        let Some(d) = self.trusted.get(&id).and_then(|p| p.displays.first().cloned()) else { return };
        if let Focus::Remote { peer, .. } = &self.focus {
            let p = peer.clone();
            self.send(&p, Msg::Release);
        } else if !self.hub.force_grab() {
            return;
        }
        let exit = self.cfg.platform.cursor();
        let (x, y) = (d.x + d.width as i32 / 2, d.y + d.height as i32 / 2);
        self.enter_remote(id, d.id, x, y, exit, "take");
    }

    // —— 热键切电脑、防误切、找光标 ——

    pub(super) fn apply_switch(&mut self) {
        self.switch = SwitchCfg::from_prefs(&self.prefs);
        self.hub.set_switch(self.switch.clone());
        self.in_gate.reset();
    }

    pub(super) fn peer_has(&self, peer: &str, v: u16) -> bool {
        self.sessions.get(peer).and_then(|c| self.conns.get(c)).is_some_and(|c| c.version >= v)
    }

    /// 热键编号（1..9 → 电脑 id）：所有电脑按同一份排列和偏好算，同一个数字在每台上都指同一台
    pub(super) fn numbers(&self) -> Vec<(u8, String)> {
        let w = World::new(&self.layout, &self.device_infos());
        let mut pos: HashMap<&str, (i64, i64)> = HashMap::new();
        for r in &w.rects {
            let e = pos.entry(r.dev.as_str()).or_insert((r.x, r.y));
            *e = (e.0.min(r.x), e.1.min(r.y));
        }
        let mut ids: Vec<(&str, &str)> = vec![(self.me.id.as_str(), self.me.name.as_str())];
        ids.extend(self.trusted.values().map(|p| (p.id.as_str(), p.name.as_str())));
        // 不在排列里的按名字排（每台电脑算出来一样）
        ids.sort_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)));
        let devs: Vec<(String, Option<(i64, i64)>)> = ids.iter().map(|(id, _)| (id.to_string(), pos.get(id).copied())).collect();
        crate::switch::numbering(&devs, self.prefs.get("switchNums").unwrap_or(&serde_json::Value::Null))
    }

    /// 修饰键 + 数字：键鼠直接去那台（不管挨不挨着），到了亮一圈告诉人光标在哪
    pub(super) fn switch_to(&mut self, n: u8) {
        let Some((_, id)) = self.numbers().into_iter().find(|(k, _)| *k == n) else { return };
        if id == self.me.id {
            self.release_local(None, "hotkeyHere");
            self.end_view("released");
            let (x, y) = self.cfg.platform.cursor();
            self.ring(x, y, "here".into());
            return;
        }
        if matches!(&self.focus, Focus::Remote { peer, .. } if *peer == id) {
            self.find_cursor("here");
            return;
        }
        if !self.collab || !self.input_ok || !self.sessions.contains_key(&id) {
            log::info!("热键切到 {id}：没开协同或对方不在线");
            return;
        }
        self.end_view("released");
        self.cmd_take_control(id.clone());
        if matches!(&self.focus, Focus::Remote { peer, .. } if *peer == id) && self.peer_has(&id, VERSION_SWITCH) {
            self.send(&id, Msg::Switch(SwitchMsg::FindCursor));
        }
    }

    pub(super) fn set_lock(&mut self, on: bool) {
        self.locked = on;
        self.hub.set_locked(on);
        match &self.focus {
            Focus::Remote { peer, .. } if self.peer_has(peer, VERSION_SWITCH) => {
                let p = peer.clone();
                self.send(&p, Msg::Switch(SwitchMsg::Lock(on)));
            }
            _ => {
                let (x, y) = self.cfg.platform.cursor();
                self.ring(x, y, if on { "lock" } else { "unlock" }.into());
            }
        }
        self.notify(Notice::Locked { on });
        self.publish();
    }

    /// 光标在哪台就在哪台亮一圈
    pub(super) fn find_cursor(&mut self, kind: &str) {
        if let Focus::Remote { peer, .. } = &self.focus {
            if self.peer_has(peer, VERSION_SWITCH) {
                let p = peer.clone();
                self.send(&p, Msg::Switch(SwitchMsg::FindCursor));
            }
            return;
        }
        let (x, y) = if self.controlled_by.is_some() { self.injector.pos() } else { self.cfg.platform.cursor() };
        self.ring(x, y, kind.into());
    }

    pub(super) fn on_switch_msg(&mut self, peer: &str, m: SwitchMsg) {
        let mine = self.controlled_by.as_deref() == Some(peer);
        let (x, y) = if mine { self.injector.pos() } else { self.cfg.platform.cursor() };
        match m {
            SwitchMsg::FindCursor => self.ring(x, y, "find".into()),
            SwitchMsg::Lock(on) => {
                if !mine {
                    return;
                }
                let was = self.lock_from.as_deref() == Some(peer);
                self.lock_from = on.then(|| peer.to_string());
                if was != on {
                    self.ring(x, y, if on { "lock" } else { "unlock" }.into());
                }
            }
        }
    }

    /// 别的电脑交过来的光标在边上停够了：还在那条边上就交出去
    pub(super) fn dwell_check(&mut self) {
        let Some(peer) = self.controlled_by.clone() else { return };
        let Some((display, side)) = self.in_gate.due(&self.switch, Instant::now()) else { return };
        let displays = self.hub.usable_displays();
        let Some(d) = displays.iter().find(|d| d.id == display) else { return };
        let (x, y) = self.injector.pos();
        let on_edge = match side {
            crate::geometry::Side::Left => x <= d.x,
            crate::geometry::Side::Right => x >= d.x + d.width as i32 - 1,
            crate::geometry::Side::Top => y <= d.y,
            crate::geometry::Side::Bottom => y >= d.y + d.height as i32 - 1,
        };
        if !on_edge || (self.lock_from.is_some() && self.lock_from == self.controlled_by) || !self.hub.may_leave(x, y) {
            return;
        }
        let push = crate::input::Push { display, side, x, y };
        self.push_out(&peer, push, &displays);
    }

    pub(super) fn release_local(&mut self, warp: Option<(i32, i32)>, why: &'static str) {
        if let Focus::Remote { peer, .. } = &self.focus {
            log::info!("键鼠从 {peer} 收回本机（落在 {warp:?}，左键{}，按着的鼠标键 {:?}）", if self.hub.is_down(0) { "按着" } else { "没按" }, self.hub.buttons_held());
        }
        self.kb_back();
        if matches!(self.focus, Focus::Local) {
            self.hub.release(warp);
            return;
        }
        if let Focus::Remote { peer, .. } = self.set_focus(Focus::Local, why) {
            self.send(&peer, Msg::Release);
            self.notify(Notice::Focus { dev: None, name: None });
        }
        self.hub.release(warp);
    }


    pub(super) fn enter_remote(&mut self, peer: String, display: String, x: i32, y: i32, exit: (i32, i32), why: &'static str) {
        // 整套键鼠过去了：只交键盘的那种先收回来（同一台也要先 Release，再 Enter 重新接管并挪光标）
        self.kb_back();
        if !self.send(&peer, Msg::Enter { display, x, y }) {
            // 交接到第三台失败：之前若在别的电脑上，界面和屏顶提示也要跟着回来
            let was_remote = matches!(self.focus, Focus::Remote { .. });
            if was_remote {
                self.set_focus(Focus::Local, "sendFailed");
            }
            self.hub.release(Some(exit));
            if was_remote {
                self.notify(Notice::Focus { dev: None, name: None });
            }
            return;
        }
        log::info!("键鼠交给 {peer}（从 {exit:?} 出去，左键{}，按着的鼠标键 {:?}）", if self.hub.is_down(0) { "按着" } else { "没按" }, self.hub.buttons_held());
        self.set_focus(Focus::Remote { peer: peer.clone(), exit, since: Instant::now(), park: None }, why);
        if self.locked && self.peer_has(&peer, VERSION_SWITCH) {
            self.send(&peer, Msg::Switch(SwitchMsg::Lock(true)));
        }
        if let Some(c) = &self.clip {
            let _ = c.send(ClipReq::Read { peer: peer.clone() });
        }
        let name = self.name_of(&peer);
        self.notify(Notice::Focus { dev: Some(peer), name: Some(name) });
    }

    /// 本机这块屏（已经给了别的电脑）现在显示的是哪台、那台上对应的屏和位置（按屏内比例换算）。
    /// 那台不在线、那份没启用（系统里没有）就没有
    pub(super) fn stranded_landing(&self, display: &str, x: i32, y: i32) -> Option<(String, String, i32, i32)> {
        let plan = self.plan.lock().unwrap();
        let m = plan.monitor_of(&self.me.id, display)?;
        let owner = m.owner.dev().filter(|o| *o != self.me.id)?.to_string();
        let to = m.copies.iter().find(|(d, i)| *d == owner && !i.starts_with("idle:"))?.1.clone();
        drop(plan);
        if !self.sessions.contains_key(&owner) {
            return None;
        }
        let mine = self.me.displays.iter().find(|d| d.id == display)?;
        let theirs = self.trusted.get(&owner)?.displays.iter().find(|d| d.id == to)?;
        let fx = ((x - mine.x) as f64 / mine.width.max(1) as f64).clamp(0.0, 1.0);
        let fy = ((y - mine.y) as f64 / mine.height.max(1) as f64).clamp(0.0, 1.0);
        let lx = theirs.x + (fx * (theirs.width.max(1) - 1) as f64).round() as i32;
        let ly = theirs.y + (fy * (theirs.height.max(1) - 1) as f64).round() as i32;
        Some((owner, to, lx, ly))
    }

    // —— 本机采集到的键鼠 ——
    pub(super) fn on_input(&mut self, c: Captured) {
        self.power_input();
        match c {
            Captured::Cross { display, side, x, y } => {
                if !self.collab {
                    self.hub.release(None);
                    return;
                }
                match self.world().cross(&self.me.id, &display, side, x, y, &|d| self.available(d)) {
                    Some(l) => {
                        // 记下顶的是哪块屏的哪条边（查「光标为什么跑去那台」时不用猜）
                        log::info!("顶到 {display} 的{}边（{x}, {y}）→ {} 的 {}", match side { crate::geometry::Side::Left => "左", crate::geometry::Side::Right => "右", crate::geometry::Side::Top => "上", crate::geometry::Side::Bottom => "下" }, self.name_of(&l.dev), l.display);
                        self.enter_remote(l.dev, l.display, l.x, l.y, (x, y), "edge");
                        self.drag_crossed_local();
                    }
                    None => {
                        log::info!("顶到 {display} 的 {side:?} 边（{x}, {y}），那边没有能去的屏：没过去");
                        self.hub.release(None)
                    }
                }
            }
            Captured::Stranded { display, x, y } => {
                if !self.collab {
                    self.hub.release(None);
                    return;
                }
                match self.stranded_landing(&display, x, y) {
                    Some((dev, to, lx, ly)) => {
                        log::info!("本机的屏都给了别的电脑：键鼠交给 {}（{display} 现在显示它的 {to}）", self.name_of(&dev));
                        self.enter_remote(dev, to, lx, ly, (x, y), "stranded");
                    }
                    None => self.hub.release(None),
                }
            }
            Captured::LocalClick => self.on_local_click(),
            Captured::DropRelease => self.local_drop_release(),
            Captured::SwitchTo(n) => self.switch_to(n),
            Captured::ToggleLock => self.set_lock(!self.locked),
            Captured::FindCursor => self.find_cursor("find"),
            Captured::Key { hid, down } if matches!(self.focus, Focus::Local) && self.kb_to.is_some() => {
                let p = self.kb_to.clone().unwrap();
                if !self.send(&p, Msg::Key { hid, down }) {
                    self.kb_back();
                }
            }
            Captured::Escape => {
                self.release_stuck("escape");
                self.release_local(None, "escape");
                self.end_view("released");
                if self.locked {
                    self.set_lock(false);
                }
                self.agent_escape();
            }
            other => {
                let Focus::Remote { peer, .. } = &self.focus else {
                    // 钩子以为交出去了，其实没有：收回
                    self.hub.release(None);
                    return;
                };
                let m = match other {
                    Captured::Motion { dx, dy } => Msg::Motion { dx, dy },
                    Captured::Button { b, down } => Msg::Button { b, down },
                    Captured::Wheel { dx, dy } => Msg::Wheel { dx, dy },
                    Captured::Key { hid, down } => Msg::Key { hid, down },
                    _ => unreachable!(),
                };
                let p = peer.clone();
                if matches!(m, Msg::Motion { .. }) {
                    self.sync_mirror(&p);
                }
                if !self.send(&p, m) {
                    self.release_local(None, "sendFailed");
                }
            }
        }
    }

}
