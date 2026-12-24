//! 引擎里显示器那一部分：读系统的屏、读显示器输入源（DDC/CI）、共享显示器归属（判断在 crate::shared，这里照结果执行）、
//! 摘屏 / 接屏 / 启用（Parked、防来回摘接 Flap）、算出通往别的电脑的边交给钩子。

use super::*;

impl Engine {
    pub(super) fn world(&self) -> World {
        let mut w = World::new(&self.layout, &self.device_infos());
        let plan = self.plan.lock().unwrap();
        for r in w.rects.iter_mut() {
            // 共享显示器归属确定了：照归属（用户的标记只在不知道时作数）
            if let Some(m) = plan.monitor_of(&r.dev, &r.display) {
                if let Some(o) = m.owner.dev() {
                    r.away = o != r.dev;
                    r.shows = o == r.dev;
                }
            }
            r.dark = self.is_dark(&plan, &r.dev, &r.display);
        }
        w
    }

    /// 这块屏暗着（光标像拔掉一样跳过）：它那台电脑自己读出来的（关着，或本机这一路一直不回话）；
    /// 或者同一块显示器接在别的电脑上的那份读出电源关着 = 整块显示器关了。
    /// 只是别的电脑那一路不回话不算：可能只是它切到了别的输入（12-15：不能因此把正在显示 Mac 的 ASUS 跳过）
    pub(super) fn is_dark(&self, plan: &crate::shared::Plan, dev: &str, id: &str) -> bool {
        let says = |d: &str, i: &str| self.dark.get(d).and_then(|s| s.get(i)).copied();
        if says(dev, id).is_some() {
            return true;
        }
        plan.monitor_of(dev, id).is_some_and(|m| m.copies.iter().any(|(d, i)| says(d, i) == Some(true)))
    }

    /// 某台电脑（本机或别的）说它哪些屏的显示器关着：本机的告诉别的电脑，重算光标的路
    pub(super) fn on_dark(&mut self, dev: String, mut d: HashMap<String, bool>) {
        if dev == self.me.id {
            // 摘掉的屏本来就读不到，不是暗了
            let parked: HashSet<String> = self.parked.list.lock().unwrap().iter().map(|p| p.id.clone()).collect();
            d.retain(|id, _| !parked.contains(id));
        }
        let before = self.dark.get(&dev).cloned().unwrap_or_default();
        if before == d {
            return;
        }
        log::info!("显示器关着 / 待机：{} {:?}（之前 {:?}）", self.name_of(&dev), d, before);
        display_log(&self.cfg.dir, serde_json::json!({ "kind": "dark", "dev": dev, "dark": d }));
        if dev == self.me.id {
            let m = dark_msg(&d);
            for &cid in self.sessions.values() {
                if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= crate::proto::VERSION_DARK_WHY) {
                    let _ = c.tx.send(m.clone());
                }
            }
        } else {
            // 别的电脑那份关了 / 开了：同一块显示器本机这份也看一眼
            self.kick_monitor_watch();
        }
        if d.is_empty() {
            self.dark.remove(&dev);
        } else {
            self.dark.insert(dev, d);
        }
        self.refresh_zones();
        self.notify(Notice::Devices);
    }

    /// 人停了一会儿又回到本机键鼠前（本机已经看过显示器了）：请别的电脑也看一眼。两秒内只说一次
    pub(super) fn on_looked(&mut self) {
        let now = Instant::now();
        if self.look_at.is_some_and(|t| now.duration_since(t) < Duration::from_secs(2)) {
            return;
        }
        self.look_at = Some(now);
        for &cid in self.sessions.values() {
            if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= crate::proto::VERSION_DARK) {
                let _ = c.tx.send(Msg::Look);
            }
        }
    }

    /// 别的电脑说人刚回来：本机的显示器看一眼（只读一次，不连着勤读）
    pub(super) fn on_look(&self) {
        if let Some(t) = &self.monitor_thread {
            self.mon.look.store(true, std::sync::atomic::Ordering::Release);
            t.unpark();
        }
    }

    /// 此刻在显示别的电脑的屏（"电脑/屏"）：各台自己读出的，加上共享显示器归属算出来的
    pub(super) fn elsewhere(&self) -> HashSet<String> {
        let mut out: HashSet<String> = self.showing.iter().flat_map(|(dev, r)| r.away.iter().map(move |id| format!("{dev}/{id}"))).collect();
        for m in &self.plan.lock().unwrap().monitors {
            if let Some(o) = m.owner.dev() {
                out.extend(m.copies.iter().filter(|(d, _)| d != o).map(|(d, i)| format!("{d}/{i}")));
            }
        }
        out
    }

    /// 读显示器输入源的线程（只有能读 DDC/CI 的系统有）。没有要读的屏时一直睡着，不花任何开销。
    ///
    /// 显示器切了输入，系统一般什么都不说（线还插着），只能问显示器。协同开着每秒问一次；
    /// 刚有动静（屏幕变了、读到的变了）的几秒里每 300 毫秒问一次，切换在一秒内就能反映出来；
    /// 读不出所以然的屏（外星人那种固定回 0x1111 的）连续几次后改成 15 秒才问一次，不白占总线；
    /// 根本不回话的屏连续 10 次后一分钟才问一次，屏幕有变化马上再问
    pub(super) fn start_monitor_watch(&mut self) {
        if !self.cfg.platform.can_read_input() {
            return;
        }
        let (ids, p, ev, inputs, mon) = (self.monitor_ids.clone(), self.cfg.platform.clone(), self.ev_tx.clone(), self.parked.inputs.clone(), self.mon.clone());
        let shared = self.parked.shared_links.clone();
        let crowded = self.parked.crowded.clone();
        let dir = self.cfg.dir.clone();
        mon.collab.store(self.collab, std::sync::atomic::Ordering::Relaxed);
        let h = std::thread::Builder::new()
            .name("monitor-input".into())
            .spawn(move || {
                let mut last: Option<crate::monitor::Report> = None;
                let mut links: HashMap<String, crate::monitor::Link> = HashMap::new();
                // 每块屏：连续读不出结论的次数、下次该读的时刻
                let mut dull: HashMap<String, (u32, Instant)> = HashMap::new();
                // 回过话的屏：以后读不到多半是正在切输入，不按「根本不回话」那样一分钟才问一次
                let mut answered: HashSet<String> = HashSet::new();
                let mut darkness = Darkness::default();
                // 每块屏连着几次没回话
                let mut misses: HashMap<String, u32> = HashMap::new();
                let mut last_dark: HashMap<String, bool> = HashMap::new();
                // 平时兜底的下一次读
                let mut due = Instant::now();
                let mut idle_prev = p.idle_ms().unwrap_or(0);
                loop {
                    let want = ids.lock().unwrap().clone();
                    if want.is_empty() {
                        if last.take().is_some_and(|l| l != crate::monitor::Report::default()) {
                            let _ = ev.send(Ev::Cmd(Cmd::Showing(Default::default())));
                        }
                        darkness = Darkness::default();
                        if !last_dark.is_empty() {
                            last_dark.clear();
                            let _ = ev.send(Ev::Cmd(Cmd::Dark(HashMap::new())));
                        }
                        mon.readings.lock().unwrap().clear();
                        std::thread::park();
                        continue;
                    }
                    let now = Instant::now();
                    let kicked = mon.kick.swap(false, std::sync::atomic::Ordering::AcqRel);
                    let looked = mon.look.swap(false, std::sync::atomic::Ordering::AcqRel);
                    // 人停了一会儿又动了键鼠：刚才可能在按显示器的按钮（切输入、关机），看一眼，也请别的电脑看一眼
                    let idle = p.idle_ms().unwrap_or(0);
                    let back = idle_prev >= RETURN_IDLE_MS && idle < RETURN_IDLE_MS;
                    idle_prev = idle;
                    if back {
                        let _ = ev.send(Ev::Cmd(Cmd::Looked));
                    }
                    if kicked {
                        // 屏幕刚变过（本机或别的电脑）：读不出的屏也重新给机会，接下来几秒读勤一点
                        dull.clear();
                        mon.burst(BURST);
                    } else if back || looked {
                        // 只看一眼：回过话的屏不等退避
                        dull.retain(|id, _| !answered.contains(id));
                    }
                    let busy = mon.fast_until.lock().unwrap().is_some_and(|t| now < t);
                    // 平时兜底只在有人用着这台时读：人没碰键鼠的时候多半正在按显示器的按钮开菜单，一问菜单就关了
                    // 不定时读（读显示器会关掉它正开着的菜单）：只在屏幕变了、人回来、别人请看一眼、刚切过输入时读
                    let calm = false;
                    let _ = (due, ACTIVE_IDLE_MS);
                    // 回过话又不回了的屏到点重试（看它是不是关了 / 又开了）
                    let retry = dull.iter().any(|(id, (_, next))| darkness.silent.contains_key(id) && now >= *next);
                    if !(kicked || back || looked || busy || calm || retry) {
                        std::thread::park_timeout(IDLE_CHECK.min(due.saturating_duration_since(now)).max(Duration::from_millis(50)));
                        continue;
                    }
                    due = now + mon.interval();
                    let learned = inputs.lock().unwrap().clone();
                    let mut r = last.clone().unwrap_or_default();
                    r.here.retain(|i| want.contains(i));
                    r.away.retain(|i| want.contains(i));
                    for id in &want {
                        if dull.get(id).is_some_and(|(_, next)| now < *next) {
                            continue;
                        }
                        let e = learned.get(id).copied().unwrap_or_default();
                        // 偶尔读错一次（显示器回的消息不对），读不到就再读一次
                        let t = Instant::now();
                        let a = p.ddc_input(id);
                        // 偶尔读错一次就再读一次；回过话的屏读不到多半是显示器正忙（用户开着它的菜单、正在切输入），不再追着问
                        let code = if a.is_some() || answered.contains(id) { a } else { p.ddc_input(id) };
                        let link = p.monitor_link(id);
                        if let Some(l) = link {
                            if links.insert(id.clone(), l) != Some(l) {
                                let _ = ev.send(Ev::Cmd(Cmd::Links(links.clone())));
                            }
                        }
                        let sh = shared.lock().unwrap().contains(id);
                        let (h, a) = e.usable(link, sh);
                        let v = crate::monitor::verdict(link, code, h, a, sh);
                        // 这次没回话：一两次当没读（显示器偶尔不理），先留着上次的结论；
                        // 连着不回才撤掉（结论没了证据就不再算数，见 shared.rs 规则 4）
                        let n_miss = if code.is_none() { *misses.entry(id.clone()).and_modify(|n| *n += 1).or_insert(1) } else { misses.remove(id); 0 };
                        let hold = code.is_none() && n_miss <= GRACE_MISSES;
                        if !hold {
                            r.here.remove(id);
                            r.away.remove(id);
                        }
                        match v {
                            Some(true) => {
                                r.here.insert(id.clone());
                            }
                            Some(false) => {
                                r.away.insert(id.clone());
                            }
                            None => {}
                        }
                        // 记下本机这一路：知道别的电脑那一路、这次读到不一样的（不用另外反复读去学）。
                        // 共享屏（同类接口还接着别的电脑）要读数能确证才记；显示器还接着另外两台以上时，
                        // 「和那一台的不同」也可能是第三台的，排除法不成立，同样要读数能确证
                        let many = crowded.lock().unwrap().contains(id);
                        if let (Some(c), Some(aw), None) = (code, e.away, e.here) {
                            if c != aw && (v == Some(true) || (!sh && !many && v != Some(false))) {
                                let mut all = inputs.lock().unwrap();
                                let x = all.entry(id.clone()).or_default();
                                x.here = Some(c);
                                x.sure = v == Some(true) || !sh;
                                save_inputs(&dir, &all);
                            }
                        }
                        if code.is_some() {
                            answered.insert(id.clone());
                        }
                        darkness.see(id, code, || p.ddc_power(id), now);
                        if v.is_some() {
                            dull.remove(id);
                        } else {
                            let n = dull.get(id).map_or(0, |d| d.0) + 1;
                            // 根本不回话的屏（Mac 的 HDMI 口经转换芯片接的那种）：每次白等半秒多，
                            // 连续 10 次后改成一分钟问一次；屏幕一变（插拔、换输入、开协同）马上再问
                            let next = if code.is_none() && n >= 10 && !answered.contains(id) {
                                now + Duration::from_secs(60)
                            } else if code.is_none() && answered.contains(id) {
                                // 回过话的屏这次没回：显示器在忙（多半人正在按它的按钮），退开 5、10、20、30 秒再问，别打断它的菜单
                                now + Duration::from_secs((5u64 << (n - 1).min(3)).min(30))
                            } else if n >= 5 {
                                now + Duration::from_secs(15)
                            } else {
                                now
                            };
                            dull.insert(id.clone(), (n, next));
                        }
                        mon.readings.lock().unwrap().insert(
                            id.clone(),
                            MonReading { code, link: link.map(|l| format!("{l:?}").to_lowercase()), verdict: v, ms: t.elapsed().as_millis() as u32, at: Instant::now() },
                        );
                    }
                    mon.readings.lock().unwrap().retain(|k, _| want.contains(k));
                    darkness.keep(&want);
                    misses.retain(|k, _| want.contains(k));
                    if darkness.dark != last_dark {
                        last_dark = darkness.dark.clone();
                        let _ = ev.send(Ev::Cmd(Cmd::Dark(last_dark.clone())));
                    }
                    if last.as_ref() != Some(&r) {
                        if last.is_some() {
                            // 刚切了输入：接下来几秒读快点，显示器常常要过一会儿才报稳定的值
                            mon.burst(BURST);
                        }
                        last = Some(r.clone());
                        if ev.send(Ev::Cmd(Cmd::Showing(r))).is_err() {
                            return;
                        }
                    }
                    std::thread::park_timeout(if mon.fast_until.lock().unwrap().is_some_and(|t| Instant::now() < t) { FAST } else { IDLE_CHECK });
                }
            })
            .ok();
        self.monitor_thread = h.map(|h| h.thread().clone());
    }

    /// 屏幕刚变过：让读输入源的线程马上读一遍
    pub(super) fn kick_monitor_watch(&self) {
        if let Some(t) = &self.monitor_thread {
            self.mon.kick.store(true, std::sync::atomic::Ordering::Release);
            t.unpark();
        }
    }

    /// 请系统在显示器变化时通知（Windows WM_DISPLAYCHANGE/设备通知，Mac 显示器重新配置回调）。
    /// 通知只是叫醒引擎去看一眼，真正的变化照旧由 refresh_displays 比出来
    pub(super) fn start_display_events(&mut self) {
        let tx = self.ev_tx.clone();
        self.display_events = self.cfg.platform.watch_displays(Arc::new(move || {
            let _ = tx.send(Ev::Cmd(Cmd::DisplaysChanged));
        }));
        if !self.display_events {
            log::info!("这个系统不会通知显示器变化，靠轮询");
        }
    }

    pub(super) fn on_displays_changed(&mut self) {
        let now = Instant::now();
        self.display_event_count += 1;
        self.display_event_at = Some(now);
        self.refresh_displays_from("event");
        // 系统往往分几步改完，过一会儿再看几次
        self.display_recheck = [300u64, 1000, 2500].iter().map(|&ms| now + Duration::from_millis(ms)).collect();
        // 系统的通知很杂（Windows 改个设置也会发），每次都去问显示器会打断它的菜单：
        // 屏单真的变了由 apply_displays 马上读；只是通知、屏单没变的，20 秒内最多读一次
        if self.raw_kick_at.is_none_or(|t| now.duration_since(t) > Duration::from_secs(20)) {
            self.raw_kick_at = Some(now);
            self.kick_monitor_watch();
        }
    }

    /// 接着但没启用的显示器给界面看。摘掉的屏（「给别的电脑用」）是本软件有意关的，排列里已经有它，不再提
    pub(super) fn idle_views(&self) -> Vec<IdleView> {
        let parked = self.parked.list.lock().unwrap().clone();
        self.idle
            .iter()
            .filter(|m| !parked.iter().any(|p| crate::geometry::same_monitor(&p.name, &m.name)))
            .map(|m| IdleView {
                name: m.name.clone(),
                used_on: self
                    .trusted
                    .values()
                    .filter(|p| self.sessions.contains_key(&p.id))
                    .find(|p| p.displays.iter().any(|d| crate::geometry::same_monitor(&d.name, &m.name)))
                    .map(|p| p.name.clone()),
            })
            .collect()
    }

    pub(super) fn monitors_status(&self) -> serde_json::Value {
        let ago = |t: Option<Instant>| t.map(|t| t.elapsed().as_millis() as u64);
        let readings: serde_json::Map<String, serde_json::Value> = self
            .mon
            .readings
            .lock()
            .unwrap()
            .iter()
            .map(|(id, r)| {
                (
                    id.clone(),
                    serde_json::json!({
                        "code": r.code.map(|c| format!("0x{c:02X}")),
                        "link": r.link,
                        "showingHere": r.verdict,
                        "readMs": r.ms,
                        "agoMs": r.at.elapsed().as_millis() as u64,
                    }),
                )
            })
            .collect();
        let shared_json = {
            let p = self.plan.lock().unwrap();
            serde_json::json!({
                "monitors": p.monitors.iter().map(|m| serde_json::json!({ "name": m.name, "owner": format!("{:?}", m.owner), "why": m.why, "copies": m.copies })).collect::<Vec<_>>(),
                "mine": p.mine.iter().map(|(id, w, why)| serde_json::json!({ "id": id, "want": format!("{w:?}"), "why": why })).collect::<Vec<_>>(),
                // 显示器关着 / 待机的屏（各台自己读出的）
                "dark": self.dark,
            })
        };
        serde_json::json!({
            "watch": if self.display_events { "events" } else { "poll" },
            "events": self.display_event_count,
            "lastEventAgoMs": ago(self.display_event_at),
            "lastChange": self.display_change.map(|(by, t)| serde_json::json!({ "by": by, "agoMs": t.elapsed().as_millis() as u64 })),
            "ddc": self.cfg.platform.can_read_input(),
            // 不定时读：只在有动静时读，动静后几秒内 FAST 一次
            "ddcEveryMs": self.monitor_thread.as_ref().and_then(|_| self.mon.fast_until.lock().unwrap().is_some_and(|t| Instant::now() < t).then_some(FAST.as_millis() as u64)),
            "ddcReads": "events",
            "monitorControl": if self.monitor_write() { "write" } else { "read" },
            "reading": readings,
            "ports": self.cfg.platform.monitor_diag(),
            "idle": self.idle.iter().map(|m| serde_json::json!({ "name": m.name, "link": m.link.map(|l| format!("{l:?}").to_lowercase()) })).collect::<Vec<_>>(),
            // 共享显示器：每块归谁、为什么；本机每块屏的决定和原因（shared.rs）
            "shared": shared_json,
            "auto": self.parked.flap.lock().unwrap().json(),
        })
    }

    /// 更新读输入源线程的屏单（显示器或配对的电脑变了时）
    pub(super) fn refresh_monitor_ids(&self) {
        self.refresh_shared_links();
        let Some(t) = &self.monitor_thread else { return };
        let others: Vec<&[Display]> = self.trusted.values().map(|p| p.displays.as_slice()).collect();
        // 同型号出现在别的电脑上的先读；另外本机所有屏也读：别的电脑可能把同一块屏「接着没启用」，
        // 它的屏单里看不到，但本机读出切走了，它才知道该把那块屏启用起来。读不出结论的屏会自己退到 15 秒
        let mut ids = crate::monitor::shared_candidates(&self.me.displays, &others);
        if !self.trusted.is_empty() {
            for d in &self.me.displays {
                if !ids.contains(&d.id) {
                    ids.push(d.id.clone());
                }
            }
        }
        let mut cur = self.monitor_ids.lock().unwrap();
        if *cur != ids {
            let wake = cur.is_empty() && !ids.is_empty();
            *cur = ids;
            if wake {
                t.unpark();
            }
        }
    }

    /// 本机接着但没启用的显示器（型号名）：告诉别的电脑，它们才知道这块显示器也接在这台上
    pub(super) fn idle_msg(&self) -> Msg {
        let mut v: Vec<String> = self.idle.iter().map(|m| m.name.clone()).chain(self.seen_names()).collect();
        v.sort();
        v.dedup();
        Msg::Idle(v)
    }

    /// 本机当过共享屏、现在系统里没有的显示器（型号名）
    pub(super) fn seen_names(&self) -> Vec<String> {
        let seen = self.seen_mon.lock().unwrap();
        let mut v: Vec<String> = seen.keys().filter(|n| !self.me.displays.iter().any(|d| crate::geometry::same_monitor(&d.name, n))).cloned().collect();
        v.sort();
        v
    }

    /// 记下本机当前当着共享屏的显示器（在本机系统里真有的那份）。多了新的就存盘、告诉别的电脑；
    /// 同一块屏的时刻一小时最多更新一次（不勤写盘）
    fn note_seen(&self, plan: &crate::shared::Plan) {
        let now = crate::store::now_ms();
        let mut added = false;
        let mut dirty = false;
        {
            let mut seen = self.seen_mon.lock().unwrap();
            for m in &plan.monitors {
                if !m.copies.iter().any(|(d, i)| *d == self.me.id && !i.starts_with("idle:")) {
                    continue;
                }
                match seen.get_mut(&m.name) {
                    Some(t) if now.saturating_sub(*t) < 3_600_000 => {}
                    Some(t) => {
                        *t = now;
                        dirty = true;
                    }
                    None => {
                        seen.insert(m.name.clone(), now);
                        added = true;
                    }
                }
            }
            if added || dirty {
                if let Ok(b) = serde_json::to_vec(&*seen) {
                    write_atomic(&self.cfg.dir.join("monitor-seen.json"), &b);
                }
            }
        }
        if added {
            let m = self.idle_msg();
            for &cid in self.sessions.values() {
                if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= crate::proto::VERSION_IDLE) {
                    let _ = c.tx.send(m.clone());
                }
            }
        }
    }

    pub(super) fn links_msg(&self) -> Msg {
        let mut v: Vec<(String, String)> = self.my_links.iter().map(|(id, l)| (id.clone(), crate::monitor::link_name(*l).to_string())).collect();
        v.sort();
        Msg::Links(v)
    }

    /// 重算本机哪些屏的接口类型和别的电脑撞了、哪些屏的显示器还接着另外两台以上（配对过的都算，不只在线的）
    pub(super) fn refresh_shared_links(&self) {
        let empty = HashMap::new();
        let none: Vec<String> = Vec::new();
        let peers: Vec<crate::monitor::PeerCopies> = self
            .trusted
            .values()
            .map(|p| (p.displays.as_slice(), self.peer_links.get(&p.id).unwrap_or(&empty), self.peer_idle.get(&p.id).map(|v| v.as_slice()).unwrap_or(&none)))
            .collect();
        let s = crate::monitor::shared_links(&self.me.displays, &self.my_links, &peers);
        let c = crate::monitor::crowded(&self.me.displays, &peers);
        {
            let mut cur = self.parked.shared_links.lock().unwrap();
            if *cur != s {
                log::info!("接口类型和别的电脑撞了的屏：{s:?}");
                *cur = s;
            }
        }
        let mut cur = self.parked.crowded.lock().unwrap();
        if *cur != c {
            log::info!("显示器还接着另外两台以上的屏：{c:?}");
            *cur = c;
        }
    }

    pub(super) fn showing_msg(&self) -> Option<Msg> {
        let r = self.showing.get(&self.me.id)?;
        let v = |s: &HashSet<String>| {
            let mut v: Vec<String> = s.iter().cloned().collect();
            v.sort();
            v
        };
        Some(Msg::Showing { here: v(&r.here), away: v(&r.away) })
    }

    /// 显示器操控是不是「读写」（默认）。「只读」时只看只显示：不切输入、不摘接、不启用、不改分辨率、不因读数改归属
    pub(super) fn monitor_write(&self) -> bool {
        self.prefs.get("monitorControl").and_then(|v| v.as_str()) != Some("read")
    }

    /// 面板上点了「重新点亮」：马上重新协商一次（只读时不做）
    pub(super) fn relink_now(&self, id: &str) {
        if !self.monitor_write() || !self.real.iter().any(|d| d.id == id) {
            log::info!("不重新协商 {id}：只读，或这块屏没启用");
            return;
        }
        let (p, dir, id) = (self.cfg.platform.clone(), self.cfg.dir.clone(), id.to_string());
        std::thread::spawn(move || {
            log::info!("面板上点了重新点亮：{id}");
            let ok = p.relink_display(&id);
            display_log(&dir, serde_json::json!({ "kind": "relink", "display": id, "ok": ok, "by": "panel" }));
        });
    }

    /// 「刷新显示器」（面板主页的按钮，或别的电脑上按的）：照软件现在显示的归属，
    /// 归本机、启用着的共享屏先切到本机这一路，再降一档分辨率拉回（重新协商）。不归本机的不碰：那台自己会做。
    /// 归本机却摘着的屏重算一遍（该接回就接回，接回后照常切输入、重新协商）。只读时什么都不做
    pub(super) fn refresh_monitors(&self, by: &str) {
        if !self.monitor_write() {
            log::info!("刷新显示器（{by}）：只读，不动");
            return;
        }
        let plan = self.plan.lock().unwrap().clone();
        let active: HashSet<String> = self.real.iter().map(|d| d.id.clone()).collect();
        let ids = refresh_targets(&plan, &self.me.id, &active);
        log::info!("刷新显示器（{by}）：本机要刷新的 {ids:?}");
        display_log(&self.cfg.dir, serde_json::json!({ "kind": "refresh", "by": by, "ids": ids }));
        self.refresh_zones();
        if !self.cfg.platform.can_relink() {
            return;
        }
        for id in ids {
            let (p, dir, inputs) = (self.cfg.platform.clone(), self.cfg.dir.clone(), self.parked.inputs.clone());
            let sh = self.parked.shared_links.lock().unwrap().contains(&id);
            let busy = self.parked.busy.clone();
            std::thread::spawn(move || {
                if busy.load(std::sync::atomic::Ordering::Acquire) {
                    log::info!("刷新显示器 {id}：正在摘接屏，跳过");
                    return;
                }
                let mut e = inputs.lock().unwrap().get(&id).copied().unwrap_or_default();
                let switched = switch_here(&*p, &id, &mut e, sh);
                let ok = p.relink_display(&id);
                std::thread::sleep(Duration::from_secs(3));
                let after = p.ddc_input(&id);
                log::info!("刷新显示器 {id}：切输入 {switched:?}，重新协商 {ok}，之后读到 {after:?}");
                display_log(&dir, serde_json::json!({ "kind": "relink", "display": id, "ok": ok, "after": after, "switched": switched == Some(true), "by": "refresh" }));
            });
        }
    }

    /// 显示器刚切到本机（本软件切的，或读出从别人那一路变成本机）：过一会儿重新协商一次
    pub(super) fn relink_switched(&self, id: &str) {
        if self.monitor_write() && self.collab && self.cfg.platform.can_relink() {
            let mut rl = self.relink.lock().unwrap();
            rl.switched.insert(id.to_string());
            rl.due.insert(id.to_string(), Instant::now() + RELINK_SWITCHED);
        }
    }

    pub(super) fn on_showing(&mut self, dev: String, r: crate::monitor::Report) {
        let was_away: HashSet<String> = if dev == self.me.id { self.showing.get(&dev).map(|p| p.away.clone().into_iter().collect()).unwrap_or_default() } else { HashSet::new() };
        let changed = if r == crate::monitor::Report::default() { self.showing.remove(&dev).is_some() } else { self.showing.insert(dev.clone(), r.clone()).as_ref() != Some(&r) };
        if !changed {
            return;
        }
        if dev == self.me.id {
            self.note_ddc_ok(r.here.iter().chain(r.away.iter()).cloned());
            // 显示器刚从别的电脑那一路切到本机（软件切的或用户按键切的）：读数对了画面也可能是黑的
            // （Windows 以为在送、显示器没接住，DDC 照样读得出），重新协商一次
            for id in r.here.iter().filter(|i| was_away.contains(*i)) {
                self.relink_switched(id);
            }
        }
        if dev != self.me.id {
            // 别的电脑读出同一块显示器换了输入：本机这份也马上读一遍（不用等兜底的慢读）
            self.kick_monitor_watch();
        }
        {
            let mut h: Vec<&String> = r.here.iter().collect();
            let mut a: Vec<&String> = r.away.iter().collect();
            h.sort();
            a.sort();
            display_log(&self.cfg.dir, serde_json::json!({ "kind": "showing", "dev": dev, "here": h, "away": a }));
        }
        if dev == self.me.id {
            let m = self.showing_msg().unwrap_or(Msg::Showing { here: vec![], away: vec![] });
            for &cid in self.sessions.values() {
                if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= VERSION_SHOWING) {
                    let _ = c.tx.send(m.clone());
                }
            }
        }
        self.refresh_zones();
        self.notify(Notice::Devices);
    }

    /// 到时候了：归本机、启用着的共享屏，本机读不出它（显示器不回话）、又没读出在显示本机，而这型号以前在本机回过话 →
    /// 电脑以为在送画面、显示器没接住：降一档再升回，重新协商一次。每次启用只做一次，只读一次显示器
    pub(super) fn relink_due(&self, now: Instant) {
        let due: Vec<String> = {
            let mut rl = self.relink.lock().unwrap();
            let ids: Vec<String> = rl.due.iter().filter(|(_, t)| now >= **t).map(|(id, _)| id.clone()).collect();
            for id in &ids {
                rl.due.remove(id);
            }
            ids
        };
        for id in due {
            let switched = self.relink.lock().unwrap().switched.remove(&id);
            let here = self.showing.get(&self.me.id).is_some_and(|r| r.here.contains(&id));
            let Some(name) = self.me.displays.iter().find(|d| d.id == id).map(|d| d.name.clone()) else { continue };
            let k = monitor_key(&name);
            if !self.monitor_write() || !self.collab || !self.relink.lock().unwrap().ok.contains(&k) || !self.real.iter().any(|d| d.id == id) {
                continue;
            }
            // 刚启用的不回话才做；刚切到本机的总做（读数判断不了黑屏）
            if !switched && here {
                continue;
            }
            // 共享屏归属没定或要摘、正摘着的不碰
            let held = self.plan.lock().unwrap().mine.iter().any(|(i, w, _)| *i == id && *w != crate::shared::Want::Use);
            if held || self.parked.list.lock().unwrap().iter().any(|d| d.id == id) {
                continue;
            }
            let p = self.cfg.platform.clone();
            let dir = self.cfg.dir.clone();
            let parking = self.parked.busy.clone();
            std::thread::spawn(move || {
                if !switched && p.ddc_input(&id).is_some() {
                    return;
                }
                // 排队这一会儿屏可能被摘了：还启用着、没在摘接才做
                if parking.load(std::sync::atomic::Ordering::Acquire) || !p.displays().iter().any(|d| d.id == id) {
                    return;
                }
                log::info!("共享显示器 {name}（{id}）{}：重新协商一次", if switched { "刚切到本机" } else { "归本机、启用着，却不回话" });
                let ok = p.relink_display(&id);
                std::thread::sleep(Duration::from_secs(3));
                let after = p.ddc_input(&id);
                display_log(&dir, serde_json::json!({ "kind": "relink", "display": id, "name": name, "ok": ok, "after": after, "switched": switched }));
            });
        }
    }

    /// 本机这一份读出在显示别的电脑、而那台自己也读出在显示它：记下「切到那台」用的编码（按电脑记）。
    /// 再把这次要给别人的屏记下给了哪台（摘之前切到那台那一路）
    fn learn_codes(&self, plan: &crate::shared::Plan) {
        let mut target = HashMap::new();
        let mut hints = HashMap::new();
        let mut others = HashMap::new();
        let mut blocked = HashSet::new();
        let mut learned = false;
        let readings = self.mon.readings.lock().unwrap();
        let mut codes = self.parked.codes.lock().unwrap();
        for m in &plan.monitors {
            let Some((_, id)) = m.copies.iter().find(|(d, _)| *d == self.me.id) else { continue };
            let Some(owner) = m.owner.dev().filter(|o| *o != self.me.id) else { continue };
            target.insert(id.clone(), owner.to_string());
            let k = monitor_key(&m.name);
            if let Some(c) = self.peer_inputs.get(owner).and_then(|p| p.get(&k)) {
                hints.insert(id.clone(), *c);
            }
            // 已知是别的电脑那几路的编码（试的时候跳过）
            let mut o: Vec<u16> = codes.get(id).map(|m| m.iter().filter(|(d, _)| *d != owner).map(|(_, c)| *c).collect()).unwrap_or_default();
            o.extend(self.peer_inputs.iter().filter(|(d, _)| *d != owner).filter_map(|(_, p)| p.get(&k).copied()));
            others.insert(id.clone(), o);
            // 还有第三台也接着这块屏、却不知道它那一路的编码：试的时候可能切到它那一路，它会当成有人把屏切给了它。这种不试
            let unknown_third = m.copies.iter().any(|(d, _)| {
                d != &self.me.id && d != owner && !codes.get(id).is_some_and(|c| c.contains_key(d)) && !self.peer_inputs.get(d).is_some_and(|p| p.contains_key(&k))
            });
            if unknown_third {
                blocked.insert(id.clone());
            }
            let owner_reads_here = m.copies.iter().any(|(d, i)| d == owner && self.showing.get(d).is_some_and(|r| r.here.contains(i)));
            if let Some(r) = readings.get(id).filter(|r| owner_reads_here && r.verdict == Some(false) && r.code.is_some()) {
                // 接口类型用读的时候记下的（主循环里不去问系统：Mac 上要等读屏线程的锁）
                let link = match r.link.as_deref() {
                    Some("hdmi") => Some(crate::monitor::Link::Hdmi),
                    Some("dp") => Some(crate::monitor::Link::Dp),
                    _ => None,
                };
                let c = crate::monitor::active_code(link, r.code.unwrap_or_default());
                if codes.entry(id.clone()).or_default().insert(owner.to_string(), c) != Some(c) {
                    learned = true;
                }
            }
        }
        if learned {
            if let Ok(b) = serde_json::to_vec(&*codes) {
                write_atomic(&self.cfg.dir.join("monitor-codes.json"), &b);
            }
        }
        *self.parked.target.lock().unwrap() = target;
        *self.parked.hints.lock().unwrap() = hints;
        *self.parked.probe.others.lock().unwrap() = others;
        *self.parked.probe.blocked.lock().unwrap() = blocked;
    }

    /// 每块显示器切到本机用哪个输入编码（本机自己读出来的，按型号记）：
    /// 读数高字节是「问它的那一路」（就是本机接它的口）→ 用它；读出确实在显示本机 → 用读到的值。
    /// 变了存下来（monitor-mine.json，屏没启用时也记得）并告诉别的电脑
    pub(super) fn update_my_inputs(&mut self) {
        let mut found: Vec<(String, u16)> = Vec::new();
        {
            let readings = self.mon.readings.lock().unwrap();
            for d in &self.me.displays {
                let Some(r) = readings.get(&d.id) else { continue };
                let Some(code) = r.code else { continue };
                let link = match r.link.as_deref() {
                    Some("hdmi") => Some(crate::monitor::Link::Hdmi),
                    Some("dp") => Some(crate::monitor::Link::Dp),
                    _ => None,
                };
                if let Some(c) = my_input_code(link, code, r.verdict) {
                    found.push((monitor_key(&d.name), c));
                }
            }
        }
        let mut changed = false;
        for (k, c) in found {
            if self.my_inputs.insert(k, c) != Some(c) {
                changed = true;
            }
        }
        if !changed {
            return;
        }
        log::info!("显示器切到本机用的输入编码：{:?}", self.my_inputs);
        if let Ok(b) = serde_json::to_vec(&self.my_inputs) {
            write_atomic(&self.cfg.dir.join("monitor-mine.json"), &b);
        }
        let m = self.my_inputs_msg();
        for &cid in self.sessions.values() {
            if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= crate::proto::VERSION_INPUTS) {
                let _ = c.tx.send(m.clone());
            }
        }
    }

    pub(super) fn my_inputs_msg(&self) -> Msg {
        let mut v: Vec<(String, u16)> = self.my_inputs.iter().map(|(k, c)| (k.clone(), *c)).collect();
        v.sort();
        Msg::MyInputs(v)
    }

    /// 本机读出了这几块屏的输入源（在显示本机或别人）：记下这型号在本机回过话
    pub(super) fn note_ddc_ok(&self, ids: impl IntoIterator<Item = String>) {
        let mut rl = self.relink.lock().unwrap();
        let mut changed = false;
        for id in ids {
            if let Some(d) = self.me.displays.iter().find(|d| d.id == id) {
                changed |= rl.ok.insert(monitor_key(&d.name));
            }
        }
        if changed {
            let mut v: Vec<&String> = rl.ok.iter().collect();
            v.sort();
            if let Ok(b) = serde_json::to_vec(&v) {
                write_atomic(&self.cfg.dir.join("ddc-ok.json"), &b);
            }
        }
    }

    /// 排列里把这几块共享显示器改成「仅那台」：pinned 记那台，别的电脑那份标走（那台只剩这一块屏时不标），那台那份取消标走。
    /// 和面板选「仅那台」写的一样。没有变化返回 None
    pub(super) fn claim_layout(&self, plan: &crate::shared::Plan) -> Option<serde_json::Value> {
        // 还没有排列（没摆过）：归属记录照样要有地方写
        let mut v = if self.layout.is_object() { self.layout.clone() } else { serde_json::json!({}) };
        let o = v.as_object_mut()?;
        let mut away: Vec<String> = crate::geometry::away_list(&self.layout);
        let before = away.clone();
        let mut pinned = o.get("pinned").and_then(|p| p.as_object()).cloned().unwrap_or_default();
        let pinned_before = pinned.clone();
        let infos = self.device_infos();
        for (name, owner) in &plan.claim {
            let Some(m) = plan.monitors.iter().find(|m| &m.name == name) else { continue };
            let k: String = name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
            pinned.retain(|key, _| !crate::geometry::same_monitor(key, name));
            pinned.insert(k, owner.clone().into());
            // 拿到的那台：这块显示器在它上面的每一份都取消标走——「接着没启用」的那份（idle:型号）接回来后换成了系统里的屏 id，
            // 以前用那个 id 标走的也要去掉（12-17 测试：取消了 idle:AW2726DL、留着 W/X，接回后 X 照旧被当成标走摘掉）
            let owner_disp: Vec<&Display> = infos.iter().filter(|x| x.id == *owner).flat_map(|x| x.displays.iter()).collect();
            let owner_ids: Vec<String> = owner_disp.iter().filter(|s| crate::geometry::same_monitor(&s.name, name)).map(|s| format!("{owner}/{}", s.id)).collect();
            away.retain(|x| !owner_ids.contains(x));
            // 那台的这份现在系统里没有（idle:）：它以前用的屏 id 不知道是哪个，那台系统里已经不存在的屏 id 的标走都去掉
            if m.copies.iter().any(|(d, i)| d == owner && i.starts_with("idle:")) {
                let prefix = format!("{owner}/");
                away.retain(|x| !x.strip_prefix(&prefix).is_some_and(|id| !id.starts_with("idle:") && !owner_disp.iter().any(|s| s.id == id)));
            }
            for (d, i) in &m.copies {
                let tag = format!("{d}/{i}");
                if d == owner {
                    away.retain(|x| *x != tag);
                } else if !away.contains(&tag) {
                    let others = infos.iter().find(|x| x.id == *d).map(|x| x.displays.iter().filter(|s| s.id != *i && !away.contains(&format!("{d}/{}", s.id))).count()).unwrap_or(0);
                    if others > 0 {
                        away.push(tag);
                    }
                }
            }
        }
        if away == before && pinned == pinned_before {
            return None;
        }
        o.insert("away".into(), away.into());
        o.insert("pinned".into(), serde_json::Value::Object(pinned));
        Some(v)
    }

    /// 重新计算共享显示器的归属、本机该摘 / 接 / 启用哪些屏、通往别的电脑的边，交给钩子。
    /// 「哪块屏在显示谁」只在 shared::Tracker 里判断一次（见 shared.rs），这里只照结果执行
    pub(super) fn refresh_zones(&self) {
        let away = crate::geometry::away_displays(&self.layout, &self.me.id);
        let claimed = self.claimed_displays(&away);
        let user_away: HashSet<String> = crate::geometry::away_list(&self.layout).into_iter().collect();
        let pinned: HashMap<String, String> =
            self.layout.get("pinned").and_then(|p| p.as_object()).map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|d| (k.clone(), d.to_string()))).collect()).unwrap_or_default();
        let infos = self.device_infos();
        let devs: Vec<crate::shared::Dev> =
            infos.iter().map(|d| crate::shared::Dev { id: &d.id, online: d.id == self.me.id || self.sessions.contains_key(&d.id), displays: &d.displays }).collect();
        let active: HashSet<String> = self.real.iter().map(|d| d.id.clone()).collect();
        let parked: HashSet<String> = self.parked.list.lock().unwrap().iter().map(|d| d.id.clone()).collect();
        // 只读：只算归属、只显示，什么都不动（不摘接、不启用、不切输入、不把认出的操作写进排列）
        let write = self.monitor_write();
        let can_act = write && self.collab && self.cfg.platform.can_detach();
        let idle: Vec<String> = if can_act { self.idle.iter().map(|m| m.name.clone()).collect() } else { Vec::new() };
        let plan = self.shared_mon.lock().unwrap().step(&crate::shared::Input {
            me: &self.me.id,
            devs,
            reports: &self.showing,
            user_away: &user_away,
            pinned: &pinned,
            active: &active,
            parked: &parked,
            idle: &idle,
            seen: &self.seen_names(),
            peer_idle: &self.peer_idle,
            peer_inputs: &self.peer_inputs,
            can_act,
            appear_ops: self.cfg.platform.appear_is_operation(),
            collab: write && self.collab,
            now: Instant::now(),
        });
        // 本机认出的操作（显示器报在显示本机 / 系统里它自己出现了）：改成「仅本机」写进排列，同步给别的电脑
        if !plan.claim.is_empty() {
            if let Some(v) = self.claim_layout(&plan) {
                log::info!("认出操作：共享显示器改归 {:?}", plan.claim);
                display_log(&self.cfg.dir, serde_json::json!({ "kind": "claim", "monitors": plan.claim }));
                let _ = self.ev_tx.send(Ev::Cmd(Cmd::SetLayout(v)));
            }
        }
        if let Some(t) = plan.recheck {
            let mut r = self.zones_recheck.lock().unwrap();
            if r.is_none_or(|x| t < x) {
                *r = Some(t + Duration::from_millis(50));
            }
        }
        self.note_seen(&plan);
        {
            // 归属变了：记进 display-log（查屏幕问题先看它）
            let mut last = self.plan.lock().unwrap();
            let owners = |p: &crate::shared::Plan| p.monitors.iter().map(|m| (m.name.clone(), m.owner.clone())).collect::<Vec<_>>();
            let changed = owners(&last) != owners(&plan);
            if changed {
                let v: Vec<serde_json::Value> = plan.monitors.iter().map(|m| serde_json::json!({ "name": m.name, "owner": format!("{:?}", m.owner), "why": m.why, "copies": m.copies })).collect();
                display_log(&self.cfg.dir, serde_json::json!({ "kind": "owner", "monitors": v }));
            }
            // 面板上「正在显示谁」「可它现在在显示 X」都照归属画：归属、理由、几份变了就让面板重取电脑列表
            // （12-17：只发了排列变了，面板还拿着几秒前的归属，说法和下拉框对不上）
            let view = |p: &crate::shared::Plan| p.monitors.iter().map(|m| (m.name.clone(), m.owner.clone(), m.why, m.copies.clone())).collect::<Vec<_>>();
            let notify = view(&last) != view(&plan);
            *last = plan.clone();
            drop(last);
            if notify {
                self.notify(Notice::Devices);
            }
        }
        self.learn_codes(&plan);
        // Windows 给同一块显示器重新编号（DISPLAY5 → DISPLAY7）时，新编号照旧编号的决定
        let mut away_now = plan.park.clone();
        away_now.extend(self.parked.aliases().into_iter().filter(|(_, old)| plan.park.contains(old)).map(|(new, _)| new));
        if write {
            let hold: HashSet<String> = plan.mine.iter().filter(|(_, w, _)| *w != crate::shared::Want::Use).map(|(id, _, _)| id.clone()).collect();
            self.parked.sync(&self.cfg.platform, &self.real, &self.cfg.dir, &away_now, &plan.auto, &claimed, &hold, plan.user, &self.ev_tx);
        } else if !parked.is_empty() && !self.parked.busy() {
            // 只读：软件不再摘接，可它以前摘下的屏也就没人接回了（12-24 ASUS 归 Mac，却一直摘在 Mac 上，显示不了 Mac）。
            // 先把软件自己摘下的屏原样还给系统（不切显示器输入、不改分辨率），之后才是完全不动
            let mut ids: Vec<&String> = parked.iter().collect();
            ids.sort();
            log::info!("只读模式：把软件以前摘下的屏还给系统 {ids:?}（不切输入）");
            display_log(&self.cfg.dir, serde_json::json!({ "kind": "readOnlyRestore", "ids": ids }));
            let none = HashSet::new();
            self.parked.sync(&self.cfg.platform, &self.real, &self.cfg.dir, &none, &none, &none, &parked, true, &self.ev_tx);
        }
        // 接回了却没出现的屏：到下次再试的时刻再算一次
        if let Some(t) = self.parked.unshown.lock().unwrap().next.filter(|t| *t > Instant::now()) {
            let mut r = self.zones_recheck.lock().unwrap();
            if r.is_none_or(|x| t < x) {
                *r = Some(t + Duration::from_millis(50));
            }
        }
        let paused = self.parked.flap.lock().unwrap().paused();
        if paused {
            // 停的这阵过了再看一次
            let mut r = self.zones_recheck.lock().unwrap();
            if r.is_none() {
                *r = Some(Instant::now() + Duration::from_secs(10));
            }
        }
        if !plan.wake.is_empty() {
            if paused {
                // 防来回摘接停着：先不启用，停完了再看
                self.shared_mon.lock().unwrap().unwake(&plan.wake);
            } else {
                log::info!("共享显示器在显示本机，启用：{:?}", plan.wake);
                self.parked.flap.lock().unwrap().record_why("enable", plan.wake.clone(), serde_json::json!({ "owner": "me" }));
                let _ = self.ev_tx.send(Ev::Cmd(Cmd::EnableIdle(Some(plan.wake.clone()))));
            }
        }
        {
            // 归本机的共享屏刚启用：过一会儿看一眼它回不回话（不回 = 电脑以为在送、显示器没接住）
            let mut rl = self.relink.lock().unwrap();
            let mine: HashSet<String> = self
                .me
                .displays
                .iter()
                .filter(|d| self.real.iter().any(|r| r.id == d.id) && plan.shows(&self.me.id, &d.id))
                .map(|d| d.id.clone())
                .collect();
            rl.seen.retain(|id| mine.contains(id));
            // 刚切到本机的那些照样等着重新协商（不只是共享屏，单接一台的屏切回本机也会黑）
            let switched = rl.switched.clone();
            rl.due.retain(|id, _| mine.contains(id) || switched.contains(id));
            for id in mine {
                if rl.seen.insert(id.clone()) && self.collab && write && self.cfg.platform.can_relink() {
                    rl.due.insert(id, Instant::now() + RELINK_AFTER);
                }
            }
        }
        self.refresh_monitor_ids();
        // 本机光标不进的屏：摘着 / 要摘的、确知不在显示本机的、本机自己读出在显示别人的
        for d in &self.me.displays {
            if plan.away(&self.me.id, &d.id) {
                away_now.insert(d.id.clone());
            }
        }
        if let Some(r) = self.showing.get(&self.me.id) {
            away_now.extend(r.away.iter().cloned());
        }
        // 显示器关着的屏：本机光标也不进
        away_now.extend(self.me.displays.iter().filter(|d| self.is_dark(&plan, &self.me.id, &d.id)).map(|d| d.id.clone()));
        self.hub.set_away(away_now);
        if !self.collab || !self.input_ok || !self.permission {
            self.shared.lock().unwrap().edges.clear();
            self.hub.set_zones(vec![]);
            self.hub.set_separated(HashSet::new());
            return;
        }
        let w = self.world();
        self.hub.set_separated(w.separated(&self.me.id));
        let z = w.zones(&self.me.id, &|d| self.available(d));
        self.shared.lock().unwrap().edges = z
            .iter()
            .map(|z| serde_json::json!({ "display": z.display, "side": format!("{:?}", z.side).to_lowercase(), "from": z.from, "to": z.to, "at": z.at, "to_dev": z.target_dev, "via": z.via }))
            .collect();
        self.hub.set_zones(z);
    }

    /// 本机没标、但别的电脑上同一块显示器（型号名一样）被标成「给别的电脑用」的屏：它该给本机用了
    pub(super) fn claimed_displays(&self, away: &HashSet<String>) -> HashSet<String> {
        let all = crate::geometry::away_list(&self.layout);
        let theirs: Vec<&str> = self
            .trusted
            .values()
            .flat_map(|p| p.displays.iter().filter(|d| all.contains(&format!("{}/{}", p.id, d.id))).map(|d| d.name.as_str()))
            .collect();
        self.me.displays.iter().filter(|d| !away.contains(&d.id) && theirs.iter().any(|n| crate::geometry::same_monitor(n, &d.name))).map(|d| d.id.clone()).collect()
    }

    /// 显示器变化（插拔、改分辨率、改缩放、摘掉 / 恢复）
    pub(super) fn refresh_displays(&mut self) {
        self.refresh_displays_from("poll");
    }

    pub(super) fn refresh_displays_from(&mut self, by: &'static str) {
        if self.displays_busy {
            // 系统通知优先：记成 event，读完马上再读一次
            if self.displays_again != Some("event") {
                self.displays_again = Some(by);
            }
            return;
        }
        self.displays_busy = true;
        let (p, tx) = (self.cfg.platform.clone(), self.ev_tx.clone());
        let spawned = std::thread::Builder::new().name("ulpc-displays".into()).spawn(move || {
            let t = Instant::now();
            let real = p.displays();
            let ms = t.elapsed().as_secs_f32() * 1000.0;
            // 接着但没启用的显示器：只在能读的系统上读，很快（CCD 查询，不开设备）
            let idle = p.idle_monitors();
            let _ = tx.send(Ev::Cmd(Cmd::DisplaysRead(real, by, ms, idle)));
        });
        if spawned.is_err() {
            self.displays_busy = false;
        }
    }

    pub(super) fn on_displays_read(&mut self, real: Vec<Display>, by: &'static str, ms: f32, idle: Vec<crate::input::IdleMonitor>) {
        self.displays_busy = false;
        if idle != self.idle {
            log::info!("接着但没启用的显示器：{:?}", idle.iter().map(|m| m.name.as_str()).collect::<Vec<_>>());
            self.idle = idle;
            let m = self.idle_msg();
            for &cid in self.sessions.values() {
                if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= crate::proto::VERSION_IDLE) {
                    let _ = c.tx.send(m.clone());
                }
            }
            self.notify(Notice::Devices);
            self.refresh_zones();
        }
        if ms > 50.0 {
            log::info!("读显示器花了 {ms:.0}ms（{by}，在后台线程，没卡键鼠）");
        }
        self.loop_stats.displays_max_ms = self.loop_stats.displays_max_ms.max(ms);
        if !real.is_empty() {
            self.real = real.clone();
        }
        self.apply_displays(real, by);
        if let Some(again) = self.displays_again.take() {
            self.refresh_displays_from(again);
        }
    }

    pub(super) fn apply_displays(&mut self, real: Vec<Display>, by: &'static str) {
        let d = self.parked.merge(real.clone());
        if d == self.me.displays && !real.is_empty() && real != self.hub_real {
            // 排列里的屏单没变（摘着的屏一直算在里面），但系统那边真的变了：摘着的屏被系统 / 用户又启用了、
            // 或者刚摘掉。共享显示器多半刚换了输入，马上读一遍
            display_log(&self.cfg.dir, serde_json::json!({ "kind": "displays", "by": by, "before": displays_brief(&self.hub_real), "after": displays_brief(&real), "parked": self.parked.list.lock().unwrap().iter().map(|d| d.id.clone()).collect::<Vec<_>>() }));
            self.hub_real = real.clone();
            self.kick_monitor_watch();
            // 钩子判断光标在哪块屏、顶哪条边用的是系统现在真有的屏：系统一变就跟上（以前只在排列里的屏单变了才更新）
            self.hub.set_displays(real.clone());
            self.refresh_zones();
        }
        if d != self.me.displays && !real.is_empty() {
            display_log(&self.cfg.dir, serde_json::json!({ "kind": "displays", "by": by, "before": displays_brief(&self.hub_real), "after": displays_brief(&real), "parked": self.parked.list.lock().unwrap().iter().map(|d| d.id.clone()).collect::<Vec<_>>() }));
            self.hub_real = real.clone();
            self.display_change = Some((by, Instant::now()));
            // 系统说会通知、却是轮询先看到的（比如 Mac 上没有主运行循环）：不再信通知，回到勤快的轮询
            if by == "poll" && self.display_events && self.display_event_at.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
                log::info!("屏幕变了但系统没通知，改回轮询");
                self.display_events = false;
            }
            // 换了屏、分辨率或位置：共享屏可能也换了输入，马上读一遍
            self.kick_monitor_watch();
            self.me.displays = d.clone();
            self.hub.set_displays(real);
            for &cid in self.sessions.values() {
                if let Some(c) = self.conns.get(&cid) {
                    let _ = c.tx.send(Msg::Displays(d.clone()));
                }
            }
            self.refresh_zones();
            self.notify(Notice::Devices);
        } else if !real.is_empty() && !self.parked.aliases().is_empty() {
            // 摘掉的屏换了编号又接回来：排列里看不出变化，但要再摘一次
            self.hub.set_displays(real);
            self.refresh_zones();
        }
    }

}

/// 读显示器输入源的线程和引擎共用的状态
/// 有动静（屏幕变了、读数变了）后读得勤的那几秒、那时多久读一次
pub(super) const BURST: Duration = Duration::from_secs(4);
pub(super) const FAST: Duration = Duration::from_millis(400);
/// 平时兜底多久读一次（协同开着 / 关着）
pub(super) const CALM_COLLAB: Duration = Duration::from_secs(10);
pub(super) const CALM: Duration = Duration::from_secs(30);
/// 平时兜底只在人用着这台时读：最近这么久内碰过键鼠
pub(super) const ACTIVE_IDLE_MS: u64 = 3000;
/// 停了这么久又碰键鼠，算「人刚回来」：看一眼显示器
pub(super) const RETURN_IDLE_MS: u64 = 2000;
/// 没事时多久看一次人回来没有（只读系统的空闲时间，不碰显示器）
pub(super) const IDLE_CHECK: Duration = Duration::from_millis(500);
/// 回过话的屏连着这么多次、这么久不回，当显示器关了（关机、待机、没信号）
pub(super) const DARK_MISSES: u32 = 3;
/// 没回话的头这么几次，上次的结论先留着
pub(super) const GRACE_MISSES: u32 = 2;
/// 连着回过这么多次话，才算稳稳回话的屏
pub(super) const RELIABLE: u32 = 3;
pub(super) const DARK_SILENT: Duration = Duration::from_secs(12);

/// 哪些屏的显示器关着 / 待机 / 没信号。只信一直稳稳回话的屏（连着回过 [`RELIABLE`] 次）：
/// 它读出电源状态不是「开」（VCP 0xD6 = 2–5），或连着 [`DARK_MISSES`] 次、[`DARK_SILENT`] 以上不回话，就当关了；
/// 一回话 / 读出开着就恢复。时灵时不灵的屏（Mac 经 HDMI 转接芯片接的那种，偶尔回一次）不回话是常态，永远不当关了
pub(super) fn dark_msg(d: &HashMap<String, bool>) -> Msg {
    let mut v: Vec<(String, bool)> = d.iter().map(|(k, v)| (k.clone(), *v)).collect();
    v.sort();
    Msg::DarkWhy(v)
}

#[derive(Default)]
pub(super) struct Darkness {
    streak: HashMap<String, u32>,
    reliable: HashSet<String>,
    /// 稳稳回话的屏从什么时候起不回、连着几次
    pub(super) silent: HashMap<String, (Instant, u32)>,
    /// 暗着的屏 → 是不是读出电源关着（true：整块显示器关了；false：只是本机这一路一直不回话）
    pub(super) dark: HashMap<String, bool>,
}

impl Darkness {
    /// 读了一次输入源（code）。power 只在稳稳回话的屏上才去读（多一次 DDC）
    pub(super) fn see(&mut self, id: &str, code: Option<u16>, power: impl FnOnce() -> Option<u16>, now: Instant) {
        if code.is_some() {
            let n = self.streak.entry(id.to_string()).or_insert(0);
            *n += 1;
            if *n >= RELIABLE {
                self.reliable.insert(id.to_string());
            }
        } else if !self.reliable.contains(id) {
            self.streak.remove(id);
        }
        if !self.reliable.contains(id) {
            return;
        }
        let power = power();
        let off = match power {
            Some(v) => (2..=5).contains(&v),
            None if code.is_none() => {
                let s = self.silent.entry(id.to_string()).or_insert((now, 0));
                s.1 += 1;
                s.1 >= DARK_MISSES && now.duration_since(s.0) >= DARK_SILENT
            }
            None => false,
        };
        if code.is_some() || power.is_some() {
            self.silent.remove(id);
        }
        if off {
            self.dark.insert(id.to_string(), power.is_some());
        } else if code.is_some() || power.is_some() {
            self.dark.remove(id);
        }
    }

    pub(super) fn keep(&mut self, want: &[String]) {
        let w = |k: &String| want.contains(k);
        self.streak.retain(|k, _| w(k));
        self.reliable.retain(|k| w(k));
        self.silent.retain(|k, _| w(k));
        self.dark.retain(|k, _| w(k));
    }
}

#[derive(Default)]
pub(super) struct MonWatch {
    /// 协同开着：读得勤一点
    pub(super) collab: std::sync::atomic::AtomicBool,
    /// 屏幕刚变过，醒来要马上全读一遍
    pub(super) kick: std::sync::atomic::AtomicBool,
    /// 人刚回到某台电脑前：醒来看一眼（只读一次）
    pub(super) look: std::sync::atomic::AtomicBool,
    /// 到这个时刻之前读得很勤（刚有动静）
    pub(super) fast_until: Mutex<Option<Instant>>,
    pub(super) readings: Mutex<HashMap<String, MonReading>>,
}

pub(super) struct MonReading {
    pub(super) code: Option<u16>,
    pub(super) link: Option<String>,
    pub(super) verdict: Option<bool>,
    pub(super) ms: u32,
    pub(super) at: Instant,
}

impl MonWatch {
    pub(super) fn burst(&self, d: Duration) {
        *self.fast_until.lock().unwrap() = Some(Instant::now() + d);
    }

    /// 下一轮读之前等多久。
    ///
    /// 读显示器（DDC/CI）会打断显示器自己的屏幕菜单：很多显示器一被问就把正开着的菜单关掉，
    /// 以前协同开着每秒问一次，用户按显示器按钮打开菜单马上就被关掉。现在靠事件、不靠勤问：
    /// - 切输入时总有一台电脑看到显示器变了（信号断了 / 来了、系统重排屏幕），那台和所有连着的电脑都马上读，
    ///   接下来几秒读得勤（[`BURST`] 内 [`FAST`] 一次），切换照样一秒左右反映出来；
    /// - 平时只是兜底：协同开着 [`CALM_COLLAB`] 一次（够人打开菜单选完输入），关着 [`CALM`] 一次
    pub(super) fn interval(&self) -> Duration {
        if self.fast_until.lock().unwrap().is_some_and(|t| Instant::now() < t) {
            FAST
        } else if self.collab.load(std::sync::atomic::Ordering::Relaxed) {
            CALM_COLLAB
        } else {
            CALM
        }
    }
}

/// 从本机桌面上摘掉的屏。摘 / 恢复要调系统的显示配置，会卡一两秒，放到单独的线程里做；
/// 做完后屏幕列表的变化由 tick 照常发现。记在 parked.json 里，软件重开后排列里还看得到它们。
///
/// 显示器支持 DDC/CI 时还顺便切它的输入源：每块屏记住「给本机用」和「给别的电脑用」时的输入源编码
/// （monitor-inputs.json），标成「给别的电脑用」就切到别的电脑那一路，给回本机就切回来。
/// 编码是从用户自己切换时读到的，第一次要用户按一下显示器的输入按钮。
pub(super) struct Parked {
    pub(super) list: Arc<Mutex<Vec<Display>>>,
    pub(super) busy: Arc<std::sync::atomic::AtomicBool>,
    /// 失败过（比如只剩这一块屏）：这一组「给别的电脑用」的屏没变之前不再重试
    pub(super) failed: Mutex<Option<Vec<String>>>,
    pub(super) inputs: Arc<Mutex<HashMap<String, Inputs>>>,
    /// 本机哪些屏的接口类型和别的电脑撞了（见 monitor::shared_links）：只按接口类型读不出是不是本机
    pub(super) shared_links: Arc<Mutex<HashSet<String>>>,
    /// 本机哪些屏的显示器还接着另外两台以上的电脑（见 monitor::crowded）：不能用排除法学本机这一路
    pub(super) crowded: Arc<Mutex<HashSet<String>>>,
    /// 上次处理过的「别的电脑上同一块显示器被标走了」的本机屏，变了才再处理
    pub(super) claimed: Mutex<Vec<String>>,
    /// Windows 把摘掉的屏重新编了号又接回来（显示器唤醒、输入切回来）：新编号 → 摘掉时的编号。
    /// 排列里照旧叫原来的编号，新编号不当成一块新屏
    pub(super) alias: Mutex<HashMap<String, String>>,
    /// 自动摘掉的屏（别的电脑读出这块显示器正显示它，不是用户标的）：摘和恢复都不去切显示器的输入
    pub(super) auto: Mutex<HashSet<String>>,
    /// 接回了却没出现的屏（显示器不在本机这一路，Windows 点不亮）、那时系统里的屏、下次再试的时刻、试了几次：
    /// 系统里的屏没变就隔一阵再试（10 秒起，每次翻倍，最多 2 分钟；显示器切过来时本机读不到它，只能这样等）
    pub(super) unshown: Arc<Mutex<Unshown>>,
    /// 本机这一份共享屏在显示别的电脑时读到的编码，按那台电脑记（屏 → 电脑 → 编码，monitor-codes.json）：
    /// 把屏给某台时切到那台的那一路（三台共用一块时「别的电脑那一路」不止一个）
    pub(super) codes: Arc<Mutex<HashMap<String, HashMap<String, u16>>>>,
    /// 这次要摘的屏给了哪台（摘之前切到那台那一路）
    pub(super) target: Mutex<HashMap<String, String>>,
    /// 给了的那台自己说的「切到它用哪个编码」（Msg::MyInputs）：本机没见过那台用它时用这个
    pub(super) hints: Mutex<HashMap<String, u16>>,
    /// 最近自动改桌面（摘 / 接 / 启用）的记录，status.monitors.history 里看；也用来防来回摘接
    pub(super) flap: Arc<Mutex<Flap>>,
    /// 给了别的电脑、却是本机最后一块开着的屏（系统不让全停：Mac Studio 只剩外星人）：显示器切过去、屏留着开着，
    /// 光标不进。记下来，同一块不反复处理
    pub(super) kept_on: Mutex<Option<String>>,
    /// 屏编号 → 型号名（monitor-ids.json）：编号变了（Mac 重启后外星人 4 → 1）时，按型号把旧编号下记的东西挪过来
    pub(super) names: Mutex<HashMap<String, String>>,
    /// 试出「切到那台用哪个编码」要用的：各型号支持的输入源（ddc-caps.json）、别的电脑报过的型号、已知属于别的电脑的编码、试过的
    pub(super) probe: Arc<Probe>,
}

#[derive(Default)]
pub(super) struct Probe {
    /// 型号键 → 显示器报的输入源（读不到记空，不再读）
    pub(super) caps: Mutex<HashMap<String, Vec<u16>>>,
    /// 电脑 → 它报过「切到它用哪个编码」的型号键（Msg::MyInputs）：那台读出显示器在显示它了
    pub(super) known: Mutex<HashMap<String, HashSet<String>>>,
    /// 屏 id → 已知是别的电脑（不是这次要给的那台）的编码，试的时候跳过
    pub(super) others: Mutex<HashMap<String, Vec<u16>>>,
    /// 试过的（屏 id, 给的那台）：没试出来就等用户按一次显示器的键，别每次都试
    pub(super) tried: Mutex<HashSet<(String, String)>>,
    /// 屏 id：还有第三台接着、它那一路的编码不知道（试可能切到它那一路），不试
    pub(super) blocked: Mutex<HashSet<String>>,
    pub(super) dir: Option<std::path::PathBuf>,
}

impl Probe {
    /// 不知道切到 owner 用哪个编码：按显示器报的输入源（没报就标准编码）一个个切过去，
    /// 那台报出「在显示我」（Msg::MyInputs 里出现这型号）就是它；都不是就切回本机这一路。每 6 秒一个，最多 4 个
    #[allow(clippy::too_many_arguments)]
    fn find(&self, p: &dyn Platform, id: &str, name: &str, mine: Option<u16>, owner: &str, codes: &Mutex<HashMap<String, HashMap<String, u16>>>, ev: &UnboundedSender<Ev>) -> Option<u16> {
        if self.blocked.lock().unwrap().contains(id) {
            log::info!("{name} 还接着别的电脑、那一路编码不知道：不试，按一次显示器的输入键切到 {owner}，之后就记住了");
            return None;
        }
        if !self.tried.lock().unwrap().insert((id.to_string(), owner.to_string())) {
            return None;
        }
        let k = monitor_key(name);
        let options = {
            let cached = self.caps.lock().unwrap().get(&k).cloned();
            match cached {
                Some(v) => v,
                None => {
                    let v = p.ddc_capabilities(id).map(|c| crate::monitor::input_options(&c)).unwrap_or_default();
                    log::info!("{name} 报的输入源：{v:02X?}");
                    let mut c = self.caps.lock().unwrap();
                    c.insert(k.clone(), v.clone());
                    if let Some(d) = &self.dir {
                        if let Ok(b) = serde_json::to_vec(&*c) {
                            write_atomic(&d.join("ddc-caps.json"), &b);
                        }
                    }
                    v
                }
            }
        };
        let others = self.others.lock().unwrap().get(id).cloned().unwrap_or_default();
        let order = crate::monitor::try_order(&options, mine, &others, None);
        if order.is_empty() {
            return None;
        }
        log::info!("不知道 {name} 切到 {owner} 用哪一路：按顺序试 {order:02X?}");
        let seen = |s: &Self| s.known.lock().unwrap().get(owner).is_some_and(|m| m.contains(&k));
        for c in order.into_iter().take(4) {
            p.ddc_set_input(id, c);
            // 告诉那台：显示器可能切到你那一路了，再启用一次（第一次启用时还没信号）
            let _ = ev.send(Ev::Cmd(Cmd::ProbeSwitched { owner: owner.to_string(), name: name.to_string() }));
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(6) {
                std::thread::sleep(Duration::from_millis(250));
                if seen(self) {
                    log::info!("{name} 切到 {c:02X} 后 {owner} 接上了：记下");
                    display_log(self.dir.as_deref().unwrap_or(std::path::Path::new(".")), serde_json::json!({ "kind": "probeInput", "name": name, "owner": owner, "code": c, "ok": true }));
                    let mut m = codes.lock().unwrap();
                    m.entry(id.to_string()).or_default().insert(owner.to_string(), c);
                    if let Some(d) = &self.dir {
                        if let Ok(b) = serde_json::to_vec(&*m) {
                            write_atomic(&d.join("monitor-codes.json"), &b);
                        }
                    }
                    return Some(c);
                }
            }
        }
        if let Some(m) = mine {
            p.ddc_set_input(id, m);
        }
        log::info!("{name} 试了几路 {owner} 都没接上：切回本机这一路。按一次显示器的输入键切到那台，之后就记住了");
        display_log(self.dir.as_deref().unwrap_or(std::path::Path::new(".")), serde_json::json!({ "kind": "probeInput", "name": name, "owner": owner, "ok": false }));
        None
    }
}

#[derive(Default)]
pub(super) struct Unshown {
    pub(super) ids: HashSet<String>,
    pub(super) real: Vec<String>,
    pub(super) next: Option<Instant>,
    pub(super) tries: u32,
}

/// 防来回摘接：自动改桌面每次都让 Windows 重排屏幕、窗口跳、光标乱，短时间内反复就先停一阵
#[derive(Default)]
pub(super) struct Flap {
    /// (什么时候, 做了什么, 哪些屏)
    pub(super) log: std::collections::VecDeque<(std::time::SystemTime, Instant, &'static str, Vec<String>)>,
    pub(super) paused_until: Option<Instant>,
    /// 计入防来回的那些（用户在面板里改的不算：那是人亲手要的，不是来回翻）
    pub(super) counted: std::collections::VecDeque<Instant>,
    /// 写 display-log.jsonl 的文件夹
    pub(super) dir: Option<std::path::PathBuf>,
}

impl Flap {
    const WINDOW: Duration = Duration::from_secs(120);
    const LIMIT: usize = 4;
    const PAUSE: Duration = Duration::from_secs(300);

    pub(super) fn record_why(&mut self, what: &'static str, ids: Vec<String>, why: serde_json::Value) {
        // 刚做完、系统屏单还没跟上又做了一遍同样的：算同一次
        if self.log.back().is_some_and(|e| e.2 == what && e.3 == ids && e.1.elapsed() < Duration::from_secs(3)) {
            return;
        }
        if let Some(d) = &self.dir {
            display_log(d, serde_json::json!({ "kind": "auto", "what": what, "ids": ids, "why": why.clone() }));
        }
        self.log.push_back((std::time::SystemTime::now(), Instant::now(), what, ids));
        while self.log.len() > 20 {
            self.log.pop_front();
        }
        let now = Instant::now();
        if why.get("user").and_then(serde_json::Value::as_bool) != Some(true) {
            self.counted.push_back(now);
        }
        self.counted.retain(|t| now.duration_since(*t) < Self::WINDOW);
        let recent = self.counted.len();
        if recent >= Self::LIMIT && self.paused_until.is_none_or(|t| now >= t) {
            log::warn!("两分钟内自动改了 {recent} 次桌面，先停 5 分钟自动摘接，免得屏幕和光标来回跳");
            if let Some(d) = &self.dir {
                display_log(d, serde_json::json!({ "kind": "flapPause", "count": recent, "pauseS": Self::PAUSE.as_secs() }));
            }
            self.paused_until = Some(now + Self::PAUSE);
        }
    }

    pub(super) fn paused(&self) -> bool {
        self.paused_until.is_some_and(|t| Instant::now() < t)
    }

    pub(super) fn json(&self) -> serde_json::Value {
        let ms = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        serde_json::json!({
            "pausedForMs": self.paused_until.and_then(|t| t.checked_duration_since(Instant::now())).map(|d| d.as_millis() as u64),
            "history": self.log.iter().map(|e| serde_json::json!({ "at": ms(e.0), "what": e.2, "ids": e.3 })).collect::<Vec<_>>(),
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct Inputs {
    pub(super) here: Option<u16>,
    pub(super) away: Option<u16>,
    /// 这两个编码是有证据时记下的（用户按显示器按钮教的、或读数能确证的那一刻）。
    /// 旧版本在拿不准时也顺手记过（12-15 LexZeon 把 Mac 的 HDMI 记成了本机这一路）：没有这个标记的，
    /// 遇到别的电脑也用同类接口接着这块屏时不作数
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) sure: bool,
}

impl Inputs {
    /// 判断时能用的「本机这一路」「别的电脑那一路」编码。
    /// 和本机接口类型对不上的「本机这一路」一定是记错了（比如用户教的时候切到了第三台）；
    /// 没证据记下的，同类接口有别的电脑也接着时（shared）不用
    pub(super) fn usable(&self, link: Option<crate::monitor::Link>, shared: bool) -> (Option<u16>, Option<u16>) {
        if shared && !self.sure {
            return (None, None);
        }
        let fits = |c: u16| {
            let Some(mine) = link else { return true };
            let a = crate::monitor::active_code(link, c);
            // 两个字节的原样读数，高字节是「问它的那一路」：那一路不是本机这类接口，就是别的电脑读到的
            // （12-24 True_Dragon 走 DP 接 ASUS，「本机这一路」却记着 0x1111 = 走 HDMI 那台读到的，切屏时把自己的 DP 当成了别的电脑）
            if a == c && c > 0xFF && crate::monitor::link_of_code(c >> 8).is_some_and(|l| l != mine) {
                return false;
            }
            crate::monitor::link_of_code(a).is_none_or(|l| l == mine)
        };
        (self.here.filter(|&c| fits(c)), self.away)
    }
}

impl Parked {
    /// 正在后台摘 / 接屏（改系统的显示器排列）
    pub(super) fn busy(&self) -> bool {
        self.busy.load(std::sync::atomic::Ordering::Acquire)
    }

    /// 系统给屏的编号会变（Mac 重启后外星人从 4 变成 1；Windows 也会对调 DISPLAY 号）。输入编码记在编号下：
    /// 一块屏的新编号下什么都没记、同型号只有它一块是这样，而旧编号已经不在了（不在系统里也不在摘着的屏里）、
    /// 同型号也只有这一个旧编号，就把旧编号下记的挪过来。拿不准（同型号几块一起换号）就不挪，等重新学
    pub(super) fn rekey(&self, dir: &std::path::Path, real: &[Display]) {
        let parked: HashSet<String> = self.list.lock().unwrap().iter().map(|d| d.id.clone()).collect();
        let alias = self.aliases();
        let mut names = self.names.lock().unwrap();
        let mut inputs = self.inputs.lock().unwrap();
        let mut codes = self.codes.lock().unwrap();
        let live = |id: &str| real.iter().any(|d| d.id == id) || parked.contains(id) || alias.values().any(|o| o == id);
        let mut moved = false;
        // 编号被另一块屏占了（12-20 LexZeon：Windows 对调编号，ASUS 的 DISPLAY1 给了笔记本屏）：
        // 这个编号下记的是原来那块显示器的，不是现在这块的。先按显示器名字收起来（"@名字"），等那块显示器在新编号下出现再还给它
        for d in real {
            let Some(old) = names.get(&d.id).cloned().filter(|n| *n != d.name) else { continue };
            let i = inputs.remove(&d.id);
            let c = codes.remove(&d.id);
            if i.is_none() && c.is_none() {
                continue;
            }
            log::info!("编号 {} 现在是 {}，原来是 {old}：原来记下的输入编码跟着 {old} 走，不留给 {}", d.id, d.name, d.name);
            display_log(dir, serde_json::json!({ "kind": "rekey", "name": old, "from": d.id, "to": format!("@{old}") }));
            if let Some(e) = i {
                inputs.insert(format!("@{old}"), e);
            }
            if let Some(e) = c {
                codes.insert(format!("@{old}"), e);
            }
            moved = true;
        }
        for d in real {
            // 收起来的那份：同名只有这一块、它自己没记过（或只记了没证据的），就还给它
            let key = format!("@{}", d.name);
            let fresh = real.iter().filter(|r| r.name == d.name).count() == 1;
            let unproven = inputs.get(&d.id).is_none_or(|e| !e.sure);
            if fresh && unproven && (inputs.contains_key(&key) || codes.contains_key(&key)) && !alias.contains_key(&d.id) {
                log::info!("{} 现在是 {}：收起来的输入编码还给它", d.name, d.id);
                display_log(dir, serde_json::json!({ "kind": "rekey", "name": d.name, "from": key, "to": d.id }));
                if let Some(e) = inputs.remove(&key) {
                    inputs.insert(d.id.clone(), e);
                }
                if let Some(e) = codes.remove(&key) {
                    codes.entry(d.id.clone()).or_default().extend(e);
                }
                moved = true;
            }
        }
        for d in real {
            let has = |id: &str| inputs.contains_key(id) || codes.contains_key(id);
            if alias.contains_key(&d.id) || has(&d.id) {
                continue;
            }
            let fresh = real.iter().filter(|r| r.name == d.name && !has(&r.id)).count();
            let stale: Vec<String> = names.iter().filter(|(id, n)| **n == d.name && !live(id) && has(id)).map(|(id, _)| id.clone()).collect();
            if fresh == 1 && stale.len() == 1 {
                let old = &stale[0];
                log::info!("{} 的编号从 {old} 变成了 {}：记下的输入编码跟过来", d.name, d.id);
                display_log(dir, serde_json::json!({ "kind": "rekey", "name": d.name, "from": old, "to": d.id }));
                if let Some(e) = inputs.remove(old) {
                    inputs.insert(d.id.clone(), e);
                }
                if let Some(e) = codes.remove(old) {
                    codes.insert(d.id.clone(), e);
                }
                names.remove(old);
                moved = true;
            }
        }
        let mut named = false;
        for d in real {
            if names.get(&d.id) != Some(&d.name) {
                names.insert(d.id.clone(), d.name.clone());
                named = true;
            }
        }
        if moved {
            save_inputs(dir, &inputs);
            if let Ok(b) = serde_json::to_vec(&*codes) {
                write_atomic(&dir.join("monitor-codes.json"), &b);
            }
        }
        if moved || named {
            if let Ok(b) = serde_json::to_vec(&*names) {
                write_atomic(&dir.join("monitor-ids.json"), &b);
            }
        }
    }

    pub(super) fn load(dir: &std::path::Path) -> Parked {
        let read = |f: &str| std::fs::read(dir.join(f)).ok();
        let list = read("parked.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut inputs: HashMap<String, Inputs> = read("monitor-inputs.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // 没被证实过的「本机这一路」不留（12-17：LexZeon 留着旧版猜的 HDMI1，其实 HDMI1 是 Mac，误导了人）。
        // 用户按按钮教、或读数能确证时会重新记下
        let mut dropped = false;
        for e in inputs.values_mut() {
            if !e.sure && e.here.take().is_some() {
                dropped = true;
            }
        }
        if dropped {
            save_inputs(dir, &inputs);
        }
        let codes: HashMap<String, HashMap<String, u16>> = read("monitor-codes.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Parked { list: Arc::new(Mutex::new(list)), busy: Arc::default(), failed: Mutex::new(None), inputs: Arc::new(Mutex::new(inputs)), claimed: Mutex::new(Vec::new()), alias: Mutex::default(), auto: Mutex::default(), unshown: Arc::default(), codes: Arc::new(Mutex::new(codes)), target: Mutex::default(), hints: Mutex::default(), kept_on: Mutex::default(), names: Mutex::new(read("monitor-ids.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()), probe: Arc::new(Probe { caps: Mutex::new(read("ddc-caps.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()), dir: Some(dir.to_path_buf()), ..Default::default() }), shared_links: Arc::default(), crowded: Arc::default(), flap: Arc::new(Mutex::new(Flap { dir: Some(dir.to_path_buf()), ..Default::default() })) }
    }

    pub(super) fn save(dir: &std::path::Path, list: &[Display]) {
        let p = dir.join("parked.json");
        if list.is_empty() {
            let _ = std::fs::remove_file(p);
        } else if let Ok(b) = serde_json::to_vec(list) {
            write_atomic(&p, &b);
        }
    }

    /// 系统现在的屏 + 摘掉的屏（排列和别的电脑照常看到它们）。
    /// 摘掉的屏换了编号又出现时，只显示原来的编号（见 alias）
    pub(super) fn merge(&self, real: Vec<Display>) -> Vec<Display> {
        let list = self.list.lock().unwrap();
        let alias = find_aliases(&list, &real);
        let mut out: Vec<Display> = real.into_iter().filter(|r| !alias.contains_key(&r.id)).collect();
        for d in list.iter() {
            if !out.iter().any(|r| r.id == d.id) {
                out.push(d.clone());
            }
        }
        *self.alias.lock().unwrap() = alias;
        out
    }

    pub(super) fn aliases(&self) -> HashMap<String, String> {
        self.alias.lock().unwrap().clone()
    }

    /// 让「摘掉的屏」和排列里标的一致：新标的摘掉，取消标记的恢复。
    /// claimed：本机没标、但别的电脑上同一块显示器被标成「给别的电脑用」的屏 —— 意思是它该给本机用了
    /// user：这次是用户刚改了「给谁用」（照办，不受防来回摘接限制）
    #[allow(clippy::too_many_arguments)]
    /// hold：共享屏里这次还没定给本机用的（刚出现在等、归属没定）：接回可以，但先不切显示器输入
    pub(super) fn sync(&self, platform: &Arc<dyn Platform>, real: &[Display], dir: &std::path::Path, away: &HashSet<String>, auto: &HashSet<String>, claimed: &HashSet<String>, hold: &HashSet<String>, user: bool, ev: &UnboundedSender<Ev>) {
        use std::sync::atomic::Ordering;
        if !platform.can_detach() || self.busy.load(Ordering::Acquire) {
            return;
        }
        self.rekey(dir, real);
        let mut want: Vec<String> = away.iter().cloned().collect();
        want.sort();
        let mut claim: Vec<String> = claimed.iter().cloned().collect();
        claim.sort();
        let new_claims: Vec<String> = {
            let mut last = self.claimed.lock().unwrap();
            let n = claim.iter().filter(|c| !last.contains(c)).cloned().collect();
            *last = claim;
            n
        };
        let failed_before = self.failed.lock().unwrap().as_ref() == Some(&want);
        let parked = self.list.lock().unwrap().clone();
        let mut detach: Vec<Display> = if failed_before { vec![] } else { real.iter().filter(|d| away.contains(&d.id)).cloned().collect() };
        // 要给出去的正是本机开着的全部屏：系统不让全停（停了就什么都看不到）。留一块开着、显示器照样切过去，光标不进它
        let keep_on: Option<String> = {
            let mut k = self.kept_on.lock().unwrap();
            if k.as_ref().is_some_and(|id| !away.contains(id) || !real.iter().any(|d| d.id == *id)) {
                *k = None;
            }
            if !detach.is_empty() && detach.len() == real.len() {
                let id = k.clone().filter(|id| detach.iter().any(|d| d.id == *id)).unwrap_or_else(|| detach[0].id.clone());
                if k.as_deref() == Some(id.as_str()) {
                    // 已经处理过（切过显示器了）：不再动它
                    detach.retain(|d| d.id != id);
                    None
                } else {
                    log::info!("要给别的电脑的屏 {id} 是本机最后一块开着的屏：系统不让停用，留着开着、光标不进，只把显示器切过去");
                    display_log(dir, serde_json::json!({ "kind": "keepOn", "id": id }));
                    let _ = ev.send(Ev::Cmd(Cmd::KeptOn));
                    *k = Some(id.clone());
                    Some(id)
                }
            } else {
                None
            }
        };
        // 上次接回没出现的：系统里的屏没变化（显示器还没切过来）就别反复试（每次都让 Windows 重排一遍）；用户亲手改的照试
        let skip: HashSet<String> = {
            let u = self.unshown.lock().unwrap();
            let now: Vec<String> = real.iter().map(|d| d.id.clone()).collect();
            if !user && u.real == now && u.next.is_some_and(|t| Instant::now() < t) { u.ids.clone() } else { HashSet::new() }
        };
        let restored: Vec<String> = parked.iter().filter(|d| !away.contains(&d.id) && !skip.contains(&d.id)).map(|d| d.id.clone()).collect();
        let restored_names: Vec<String> = parked.iter().filter(|d| !away.contains(&d.id) && !skip.contains(&d.id)).map(|d| d.name.clone()).collect();
        if detach.is_empty() && restored.is_empty() && new_claims.is_empty() {
            return;
        }
        // 短时间里已经自动摘接了好几次：先不动（用户亲手改的照办），停的这阵过了再按当时的情况来
        if !user && new_claims.is_empty() && self.flap.lock().unwrap().paused() {
            return;
        }
        {
            let mut f = self.flap.lock().unwrap();
            let mut a: Vec<&String> = auto.iter().collect();
            a.sort();
            let why = serde_json::json!({ "away": want, "auto": a, "user": user });
            let parking: Vec<String> = detach.iter().map(|d| d.id.clone()).filter(|id| Some(id) != keep_on.as_ref()).collect();
            if !parking.is_empty() {
                f.record_why("park", parking, why.clone());
            }
            if !restored.is_empty() {
                f.record_why("restore", restored.clone(), why);
            }
        }
        *self.failed.lock().unwrap() = None;
        self.busy.store(true, Ordering::Release);
        // 自动的：之前自动摘的 + 这次要自动摘的，这些都不碰显示器输入（显示器自己已经切走 / 切回来了）
        let quiet: HashSet<String> = {
            let mut a = self.auto.lock().unwrap();
            let q: HashSet<String> = a.iter().chain(auto.iter()).cloned().collect();
            *a = auto.iter().filter(|id| away.contains(*id)).cloned().collect();
            q
        };
        let hold = hold.clone();
        let (list, busy, p, dir, ev, inputs) = (self.list.clone(), self.busy.clone(), platform.clone(), dir.to_path_buf(), ev.clone(), self.inputs.clone());
        let unshown = self.unshown.clone();
        let shared = self.shared_links.lock().unwrap().clone();
        let alias = self.aliases();
        let to_code: HashMap<String, u16> = {
            let codes = self.codes.lock().unwrap();
            let hints = self.hints.lock().unwrap();
            self.target.lock().unwrap().iter().filter_map(|(id, dev)| codes.get(id).and_then(|m| m.get(dev)).or_else(|| hints.get(id)).map(|c| (id.clone(), *c))).collect()
        };
        let probe = self.probe.clone();
        let codes = self.codes.clone();
        let target = self.target.lock().unwrap().clone();
        std::thread::spawn(move || {
            let mut inp = inputs.lock().unwrap().clone();
            let before = inp.clone();
            let mut keep: Vec<Display> = parked.iter().filter(|d| want.contains(&d.id) || skip.contains(&d.id)).cloned().collect();
            let mut ok = true;
            // Windows 恢复只能「全部扩展」：顺带启用了的、本来没启用的别的屏（比如正在显示别的电脑的 ASUS）再放回去
            let mut extra: Vec<String> = Vec::new();
            let mut missing: HashSet<String> = HashSet::new();
            if !restored.is_empty() {
                let shown: Vec<String> = p.displays().into_iter().map(|d| d.id).collect();
                // 恢复会把摘掉的屏一起放回来，还要摘的再摘一次
                if let Err(e) = p.restore_displays() {
                    log::warn!("恢复显示器失败：{e}");
                    ok = false;
                }
                std::thread::sleep(Duration::from_millis(800));
                // 接回了却没出现（显示器在别的电脑那一路，这一路没信号）：还留在摘掉的单子里——别的电脑照样看得到这一份，
                // 显示器切过来、Windows 自己点亮时算一次操作（12-17：TD 外星人接回失败后整块从共享屏里消失）
                let now_ids: Vec<String> = p.displays().into_iter().map(|d| d.id).collect();
                missing = restored.iter().filter(|id| !now_ids.contains(id)).cloned().collect();
                if !missing.is_empty() {
                    log::info!("接回的屏没出现（显示器多半不在本机这一路）：{missing:?}，留在摘掉的单子里");
                    display_log(&dir, serde_json::json!({ "kind": "restoreMissing", "ids": missing }));
                    keep.extend(parked.iter().filter(|d| missing.contains(&d.id)).cloned());
                }
                {
                    let mut u = unshown.lock().unwrap();
                    u.tries = if missing.is_empty() { 0 } else { u.tries + 1 };
                    u.next = (!missing.is_empty()).then(|| Instant::now() + Duration::from_secs((10u64 << (u.tries - 1).min(4)).min(120)));
                    u.ids = missing.clone();
                    u.real = now_ids;
                }
                let names: Vec<String> = restored_names.clone();
                extra = p
                    .displays()
                    .into_iter()
                    .filter(|d| !shown.contains(&d.id) && !restored.contains(&d.id) && !names.iter().any(|n| crate::geometry::same_monitor(n, &d.name)))
                    .filter(|d| !keep.iter().any(|k| k.id == d.id || crate::geometry::same_monitor(&k.name, &d.name)))
                    .map(|d| d.id)
                    .collect();
            }
            // 给回本机的屏：切回本机那一路输入
            // 归属还没定给本机的（比如系统里刚出现、还在等）不切：先切了显示器，读数就跟着变，自己把归属搅乱
            for id in restored.iter().chain(new_claims.iter()).filter(|id| !quiet.contains(*id) && !missing.contains(*id)) {
                if hold.contains(id) {
                    log::info!("给回本机的屏 {id}：归属还没定给本机，先不切显示器输入");
                    continue;
                }
                // 不知道本机这一路的编码就不切（不反复读显示器去学：会打断显示器菜单）；面板提示按显示器的输入键
                if switch_here(&*p, id, inp.entry(id.clone()).or_default(), shared.contains(id)) == Some(true) {
                    let _ = ev.send(Ev::Cmd(Cmd::SwitchedHere(id.clone())));
                }
            }
            // 新标走的屏：显示器还在本机这一路就切到别的电脑那一路；已经切过去了就记住那一路的编码
            for d in &detach {
                let stays_on = keep_on.as_deref() == Some(d.id.as_str());
                if quiet.contains(&d.id) {
                    if !stays_on && !keep.iter().any(|k| k.id == d.id) {
                        keep.push(d.clone());
                    }
                    continue;
                }
                // 换了编号的屏：输入源编码记在原来的编号下，列表里也只留原来那一项
                let key = alias.get(&d.id).cloned().unwrap_or_else(|| d.id.clone());
                let e = inp.entry(key).or_default();
                let link = p.monitor_link(&d.id);
                let sh = shared.contains(&d.id);
                let (here, away) = e.usable(link, sh);
                // 给了哪台就切到那台的那一路（见过那台在用时读到的编码）；没见过才用「别的电脑那一路」
                let away = to_code.get(&d.id).copied().or(away);
                let cur = p.ddc_input(&d.id);
                log::info!("摘屏 {}：读到 {cur:?}，本机这一路 {here:?}，别的电脑那一路 {away:?}{}", d.id, if cur.is_some() && cur == here && away.is_some() { "，切过去" } else { "" });
                match cur {
                    Some(c) if Some(c) == here => {
                        if let Some(a) = away {
                            p.ddc_set_input(&d.id, a);
                        } else if let Some(o) = target.get(&d.id) {
                            probe.find(&*p, &d.id, &d.name, Some(crate::monitor::active_code(link, c)), o, &codes, &ev);
                        }
                    }
                    // 只在读数能确证的时候记：明明在显示本机 → 本机这一路；明明不是本机 → 别的电脑那一路。拿不准不记
                    // 已经确证过另一个「本机这一路」：同类接口出现了两个编码，说明还有别的电脑用这类接口，读数不能再当确证
                    Some(c) if e.sure && here.is_some_and(|h| h != c) && crate::monitor::verdict(link, Some(c), None, None, sh) == Some(true) => {
                        log::info!("摘屏 {}：读到 {c:02X}，和记下的本机这一路 {:02X?} 是同类接口：不改记下的，当成别的电脑那一路", d.id, e.here);
                        e.away = Some(c);
                    }
                    Some(c) => match crate::monitor::verdict(link, Some(c), None, None, sh) {
                        Some(true) => {
                            e.here = Some(c);
                            e.sure = true;
                            if e.away == Some(c) {
                                e.away = None;
                            }
                            if let Some(a) = to_code.get(&d.id).copied().or(e.away) {
                                p.ddc_set_input(&d.id, a);
                            } else if let Some(o) = target.get(&d.id) {
                                probe.find(&*p, &d.id, &d.name, Some(crate::monitor::active_code(link, c)), o, &codes, &ev);
                            }
                        }
                        Some(false) => {
                            e.away = Some(c);
                            if e.here == Some(c) {
                                e.here = None;
                            }
                        }
                        // 说不清：用户刚标「给别的电脑用」，多半已经按按钮切过去了，记成别的电脑那一路（不算有证据；
                        // 同类接口有别的电脑也接着时不用，见 Inputs::usable）
                        None => {
                            if e.here != Some(c) {
                                e.away = Some(c);
                            }
                        }
                    },
                    None => {}
                }
                if !stays_on && !alias.contains_key(&d.id) && !keep.iter().any(|k| k.id == d.id) {
                    keep.push(d.clone());
                }
            }
            if (!keep.is_empty() && !(restored.is_empty() && detach.is_empty())) || !extra.is_empty() {
                // 没出现的那几块本来就不在系统里，不用再摘
                let mut ids: Vec<String> = keep.iter().filter(|d| !missing.contains(&d.id) && !skip.contains(&d.id)).map(|d| d.id.clone()).collect();
                ids.extend(detach.iter().filter(|d| alias.contains_key(&d.id)).map(|d| d.id.clone()));
                ids.extend(extra.iter().cloned());
                if let Err(e) = if ids.is_empty() { Ok(()) } else { p.detach_displays(&ids) } {
                    log::warn!("摘掉显示器失败：{e}");
                    keep.clear();
                    ok = false;
                }
            }
            Parked::save(&dir, &keep);
            *list.lock().unwrap() = keep;
            // 只写回这次改了的那几块：摘接途中主循环可能刚从读数学到了别的（12-17 测试偶发：接回途中学到的「本机这一路」被旧副本盖掉，
            // 下次标走时把本机这一路当成了别的电脑那一路）
            if inp != before {
                let mut cur = inputs.lock().unwrap();
                for (id, e) in &inp {
                    if before.get(id) != Some(e) {
                        cur.insert(id.clone(), *e);
                    }
                }
                save_inputs(&dir, &cur);
            }
            busy.store(false, Ordering::Release);
            let _ = ev.send(Ev::Cmd(Cmd::ParkDone { failed: (!ok).then_some(want) }));
        });
    }
}

/// 「全部扩展」以后：本来没启用、也不是要启用的那几块（型号名）的屏，再摘回去（不记进 parked，照旧是「接着没启用」）
pub(super) fn undo_extra(p: &dyn Platform, before: &[String], names: &[String]) -> Result<(), String> {
    let extra: Vec<String> =
        p.displays().into_iter().filter(|d| !before.contains(&d.id) && !names.iter().any(|n| crate::geometry::same_monitor(n, &d.name))).map(|d| d.id).collect();
    if extra.is_empty() {
        return Ok(());
    }
    p.detach_displays(&extra)
}

/// 摘掉的屏（parked）不在系统列表里了，系统里却多出一块同型号的屏：多半是 Windows 给它换了编号。
/// 只在毫无歧义时认：这个型号在系统里只有一块，摘掉的里也只有一块。两块一模一样的显示器不猜
pub(super) fn find_aliases(parked: &[Display], real: &[Display]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for p in parked.iter().filter(|p| !real.iter().any(|r| r.id == p.id)) {
        let same: Vec<&Display> = real.iter().filter(|r| crate::geometry::same_monitor(&p.name, &r.name)).collect();
        let twins = parked.iter().filter(|q| crate::geometry::same_monitor(&p.name, &q.name)).count();
        if let [r] = same.as_slice() {
            if twins == 1 && !parked.iter().any(|q| q.id == r.id) {
                out.insert(r.id.clone(), p.id.clone());
            }
        }
    }
    out
}

/// 「刷新显示器」时本机要处理的屏：归本机的共享显示器在本机启用着的那一份
pub(super) fn refresh_targets(plan: &crate::shared::Plan, me: &str, active: &HashSet<String>) -> Vec<String> {
    let mut v: Vec<String> = plan
        .monitors
        .iter()
        .filter(|m| m.owner.dev() == Some(me))
        .flat_map(|m| m.copies.iter().filter(|(d, i)| d == me && active.contains(i)).map(|(_, i)| i.clone()))
        .collect();
    v.sort();
    v.dedup();
    v
}

/// 归本机的共享屏启用后多久看它回不回话
pub(super) const RELINK_AFTER: Duration = Duration::from_secs(6);
/// 显示器刚切到本机后多久重新协商（等它切稳）
pub(super) const RELINK_SWITCHED: Duration = Duration::from_secs(2);

/// 黑屏自动重新协商（见 Engine::relink_due）
#[derive(Default)]
pub(super) struct Relink {
    /// 本机启用着、归本机的共享屏（屏 id）：已经排过一次看的
    pub(super) seen: HashSet<String>,
    /// 屏 id → 什么时候看
    pub(super) due: HashMap<String, Instant>,
    /// 在本机回过话（DDC 读得出）的显示器型号键：只有这些才会因为不回话而重新协商（有的显示器本来就读不出，别去闪它）
    pub(super) ok: HashSet<String>,
    /// 刚从别的电脑那一路切到本机的屏：到点不管回不回话都重新协商一次
    pub(super) switched: HashSet<String>,
}

pub(super) fn save_inputs(dir: &std::path::Path, inp: &HashMap<String, Inputs>) {
    if let Ok(b) = serde_json::to_vec(inp) {
        write_atomic(&dir.join("monitor-inputs.json"), &b);
    }
}

/// 让显示器切到本机这一路。None：还不知道本机这一路的编码（读到的就是别的电脑那一路，或者读不到）；
/// Some(true)：这次切了；Some(false)：已经在本机这一路 / 读不到没切
pub(super) fn switch_here(p: &dyn Platform, id: &str, e: &mut Inputs, shared: bool) -> Option<bool> {
    let link = p.monitor_link(id);
    let (here, away) = e.usable(link, shared);
    let mut cur = p.ddc_input(id);
    // 刚接回来的屏，系统要一会儿才能经它读写显示器（12-17 LexZeon：接回 0.8 秒时读不到，就没切，
    // 显示器停在 Mac 那一路）。知道本机这一路时多读几次，最多 3 秒；读不到就不切（不盲写）
    for _ in 0..6 {
        if cur.is_some() || here.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
        cur = p.ddc_input(id);
    }
    log::info!("给回本机的屏 {id}：读到 {cur:?}，本机这一路 {here:?}{}", if here.is_some_and(|h| cur.is_some_and(|c| c != h)) { "，切过来" } else { "" });
    match (here, cur) {
        (Some(h), Some(c)) if c != h => {
            // 切完要确认停住了：有的显示器切过去一时没信号，会自己跳回还有信号的那一路（12-17 ASUS：LexZeon 切到 HDMI2，
            // 不到 3 秒自己跳回 Mac 的 HDMI1，随后的重新协商对着别的输入做，等于没做）。跳走了就再切，隔得越来越久，最多 3 次；
            // 读不到（显示器正在重新握手）就再等等。最后还在别的那一路：不算切过来（不重新协商），记一行
            let mut tries = 0;
            let mut last = None;
            'outer: while tries < 3 {
                p.ddc_set_input(id, h);
                tries += 1;
                let wait = Duration::from_millis(2000 + 1000 * tries as u64);
                let t0 = std::time::Instant::now();
                loop {
                    std::thread::sleep(Duration::from_millis(250));
                    last = p.ddc_input(id);
                    match last {
                        Some(c) if c == h => {
                            if t0.elapsed() >= wait {
                                break 'outer;
                            }
                        }
                        Some(_) => {
                            log::info!("给回本机的屏 {id}：切过来后显示器自己跳回了 {last:?}（第 {tries} 次），再切");
                            continue 'outer;
                        }
                        None if t0.elapsed() >= wait * 3 => break 'outer,
                        None => {}
                    }
                }
            }
            if last.is_some_and(|c| c != h) {
                log::info!("给回本机的屏 {id}：切了 {tries} 次显示器还是跳回 {last:?}，先不重新协商");
                return Some(false);
            }
            Some(true)
        }
        (Some(_), _) => Some(false),
        // 读数能确证是本机这一路才记（只凭「和别的电脑那一路不同」不够：可能是第三台）
        (None, Some(c)) if crate::monitor::verdict(link, Some(c), None, None, shared) == Some(true) && away.is_some_and(|a| a != c) => {
            e.here = Some(c);
            e.sure = true;
            Some(false)
        }
        _ => None,
    }
}

#[cfg(test)]
mod switch_tests {
    use super::*;
    use crate::input::virt::Virtual;

    fn virt() -> Virtual {
        let v = Virtual::new(vec![Display { id: "D1".into(), name: "Mon".into(), width: 1080, height: 1920, x: 0, y: 0, physical_mm: [0, 0], scale: 1.0 }]);
        v.inputs.lock().unwrap().insert("D1".into(), 0x11);
        v
    }

    /// 切过去后显示器自己跳回别的输入：再切，直到停住；停住了才算切过来（才去重新协商）
    #[test]
    fn switch_here_retries_when_the_monitor_jumps_back() {
        let v = virt();
        v.bounce.lock().unwrap().insert("D1".into(), (0x11, 1));
        let mut e = Inputs { here: Some(0x12), away: Some(0x11), sure: true };
        assert_eq!(switch_here(&v, "D1", &mut e, true), Some(true));
        assert_eq!(v.inputs.lock().unwrap()["D1"], 0x12);
        // 一直跳回去：不算切过来，不重新协商
        let v = virt();
        v.bounce.lock().unwrap().insert("D1".into(), (0x11, 99));
        assert_eq!(switch_here(&v, "D1", &mut e, true), Some(false));
        // 本来就停在本机这一路：不切
        let v = virt();
        v.inputs.lock().unwrap().insert("D1".into(), 0x12);
        assert_eq!(switch_here(&v, "D1", &mut e, true), Some(false));
    }
}

#[cfg(test)]
mod flap_tests {
    use super::*;

    #[test]
    pub(super) fn pauses_after_repeated_auto_changes() {
        let mut f = Flap::default();
        for i in 0..3 {
            f.record_why("park", vec![format!("D{i}")], serde_json::Value::Null);
            assert!(!f.paused());
        }
        f.record_why("restore", vec!["D0".into()], serde_json::Value::Null);
        assert!(f.paused());
        assert_eq!(f.json()["history"].as_array().unwrap().len(), 4);
    }
}

#[cfg(test)]
mod flap_dedup_tests {
    use super::*;

    #[test]
    pub(super) fn same_change_twice_counts_once() {
        let mut f = Flap::default();
        f.record_why("park", vec!["D5".into()], serde_json::Value::Null);
        f.record_why("park", vec!["D5".into()], serde_json::Value::Null);
        f.record_why("restore", vec!["D5".into()], serde_json::Value::Null);
        f.record_why("park", vec!["D5".into()], serde_json::Value::Null);
        assert!(!f.paused());
        assert_eq!(f.log.len(), 3);
    }

    /// 12-17：面板里连改 4 次「给谁用」把自动摘接停了 5 分钟，之后再改就不照办了。用户亲手改的不算来回翻
    #[test]
    pub(super) fn user_changes_do_not_pause() {
        let mut f = Flap::default();
        for i in 0..6 {
            f.record_why(if i % 2 == 0 { "park" } else { "restore" }, vec!["D1".into()], serde_json::json!({ "user": true }));
        }
        assert!(!f.paused());
        assert_eq!(f.json()["history"].as_array().unwrap().len(), 6);
    }
}

#[cfg(test)]
mod darkness_tests {
    use super::*;

    /// 真机（12-15 build.200）：Mac 经 HDMI 转接芯片接的 ASUS 偶尔回一次话、平时不回，被当成关了。
    /// 时灵时不灵的屏不回话是常态，永远不当关了；也不去问它的电源状态
    #[test]
    fn flaky_monitor_is_never_dark() {
        let mut d = Darkness::default();
        let t0 = Instant::now();
        let mut asked = 0;
        for i in 0..40u64 {
            let code = if i % 7 == 3 || i == 0 { Some(0x0F) } else { None };
            d.see("5", code, || {
                asked += 1;
                None
            }, t0 + Duration::from_secs(i * 5));
        }
        assert!(d.dark.is_empty());
        assert_eq!(asked, 0, "不稳的屏不多问电源状态");
    }

    #[test]
    fn steady_monitor_goes_dark_when_silent_or_off_and_comes_back() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut d = Darkness::default();
        for i in 0..3 {
            d.see("1", Some(0x0F), || Some(1), at(i));
        }
        // 电源状态读出软关：马上算关
        d.see("1", Some(0x0F), || Some(4), at(4));
        assert!(d.dark.contains_key("1"));
        d.see("1", Some(0x0F), || Some(1), at(5));
        assert!(d.dark.is_empty());
        // 不回话：一两次不算，连着 3 次、12 秒以上才算
        d.see("1", None, || None, at(10));
        d.see("1", None, || None, at(15));
        assert!(d.dark.is_empty(), "偶尔不回不能当关了");
        d.see("1", None, || None, at(25));
        assert!(d.dark.contains_key("1"));
        // 又回话了：恢复
        d.see("1", Some(0x0F), || None, at(30));
        assert!(d.dark.is_empty());
        // 屏拔掉了：忘掉
        d.keep(&[]);
        assert!(d.silent.is_empty() && d.dark.is_empty());
    }
}

/// 从一次读数看出「切到本机用哪个编码」：高字节是本机接它的那一路（AW2726DL 这类）就是它；
/// 确知在显示本机（verdict）就是读到的那一路。看不出来返回 None
pub(super) fn my_input_code(link: Option<crate::monitor::Link>, code: u16, verdict: Option<bool>) -> Option<u16> {
    use crate::monitor::link_of_code;
    let (hi, lo) = (code >> 8, code & 0xFF);
    if hi != 0 && link.is_some() && link_of_code(hi) == link && link_of_code(lo).is_some() {
        return Some(hi);
    }
    (verdict == Some(true)).then(|| crate::monitor::active_code(link, code)).filter(|c| link_of_code(*c).is_some())
}

pub(super) fn monitor_key(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

#[cfg(test)]
mod rekey_tests {
    use super::*;

    fn d(id: &str, name: &str) -> Display {
        Display { id: id.into(), name: name.into(), width: 1920, height: 1080, x: 0, y: 0, physical_mm: [0, 0], scale: 1.0 }
    }

    /// 编号变了，记下的输入编码跟着型号走；同型号两块一起换号拿不准就不挪
    #[test]
    fn learned_inputs_follow_a_renumbered_screen() {
        let dir = std::env::temp_dir().join(format!("ulpc-rekey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = Parked::load(&dir);
        p.rekey(&dir, &[d("4", "AW"), d("7", "Twin"), d("8", "Twin")]);
        p.inputs.lock().unwrap().insert("4".into(), Inputs { here: Some(0x0F0F), away: None, sure: true });
        p.codes.lock().unwrap().insert("4".into(), HashMap::from([("td".to_string(), 0x11u16)]));
        for id in ["7", "8"] {
            p.inputs.lock().unwrap().insert(id.into(), Inputs { here: Some(0x0F), away: None, sure: true });
        }
        // 重启后：外星人 4 → 1，两块 Twin 7/8 → 2/3
        let real = [d("1", "AW"), d("2", "Twin"), d("3", "Twin")];
        p.rekey(&dir, &real);
        let inp = p.inputs.lock().unwrap();
        assert_eq!(inp.get("1").and_then(|e| e.here), Some(0x0F0F));
        assert!(!inp.contains_key("4"));
        assert_eq!(p.codes.lock().unwrap().get("1").and_then(|m| m.get("td")).copied(), Some(0x11));
        assert!(!inp.contains_key("2") && !inp.contains_key("3"), "同型号几块一起换号不挪");
        drop(inp);
        // 重新读出来还在（存了盘）
        let q = Parked::load(&dir);
        assert!(q.inputs.lock().unwrap().contains_key("1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 12-20 LexZeon：Windows 对调编号，ASUS 原来的 DISPLAY1 给了笔记本屏、ASUS 成了 DISPLAY2。
    /// DISPLAY1 下记的 HDMI2（本机这一路）是 ASUS 的，要跟着 ASUS 到 DISPLAY2，不能留给笔记本屏、
    /// 也不能让 ASUS 在 DISPLAY2 下从头再学（再学时 Mac 不在线，Mac 的 HDMI1 就被当成了本机这一路）
    #[test]
    fn learned_inputs_follow_a_monitor_when_windows_swaps_numbers() {
        let dir = std::env::temp_dir().join(format!("ulpc-rekey-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = Parked::load(&dir);
        p.rekey(&dir, &[d("DISPLAY1", "ASUS PA279"), d("DISPLAY2", "ATNA60HC04-0")]);
        p.inputs.lock().unwrap().insert("DISPLAY1".into(), Inputs { here: Some(0x12), away: Some(0x11), sure: true });
        // 对调
        p.rekey(&dir, &[d("DISPLAY1", "ATNA60HC04-0"), d("DISPLAY2", "ASUS PA279")]);
        let inp = p.inputs.lock().unwrap().clone();
        assert_eq!(inp.get("DISPLAY2").and_then(|e| e.here), Some(0x12));
        assert!(!inp.contains_key("DISPLAY1"), "笔记本屏下不留 ASUS 的编码");
        // ASUS 那时没出现（摘着、显示器在别的电脑那一路）：先收着，出现了再还
        let q = Parked::load(&dir);
        q.rekey(&dir, &[d("DISPLAY2", "ASUS PA279"), d("DISPLAY1", "ATNA60HC04-0")]);
        q.inputs.lock().unwrap().insert("DISPLAY2".into(), Inputs { here: Some(0x12), away: None, sure: true });
        q.rekey(&dir, &[d("DISPLAY1", "ASUS PA279"), d("DISPLAY3", "ATNA60HC04-0")]);
        assert_eq!(q.inputs.lock().unwrap().get("DISPLAY1").and_then(|e| e.here), Some(0x12));
        q.rekey(&dir, &[d("DISPLAY1", "ATNA60HC04-0")]);
        assert!(q.inputs.lock().unwrap().contains_key("@ASUS PA279"), "ASUS 不在时收着");
        q.rekey(&dir, &[d("DISPLAY1", "ATNA60HC04-0"), d("DISPLAY4", "ASUS PA279")]);
        let inp = q.inputs.lock().unwrap();
        assert_eq!(inp.get("DISPLAY4").and_then(|e| e.here), Some(0x12));
        assert!(!inp.contains_key("@ASUS PA279"));
        drop(inp);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod refresh_tests {
    use super::*;
    use crate::shared::{Monitor, Owner, Plan};

    /// 刷新只动归本机、本机启用着的那份；归别人的、归属不明的、本机摘着的都不碰
    #[test]
    fn refresh_touches_only_my_active_copies() {
        let m = |name: &str, owner: Owner, copies: &[(&str, &str)]| Monitor { name: name.into(), copies: copies.iter().map(|(d, i)| (d.to_string(), i.to_string())).collect(), owner, why: "test" };
        let plan = Plan {
            monitors: vec![
                m("ASUS", Owner::Sure("lz".into()), &[("lz", "DISPLAY2"), ("mac", "5"), ("td", "DISPLAY5")]),
                m("AW", Owner::Sure("mac".into()), &[("mac", "3"), ("lz", "DISPLAY3")]),
                m("Dell", Owner::Unknown, &[("lz", "DISPLAY4"), ("td", "DISPLAY6")]),
                m("LG", Owner::Likely("lz".into()), &[("lz", "DISPLAY7"), ("td", "DISPLAY8")]),
            ],
            ..Default::default()
        };
        let active: HashSet<String> = ["DISPLAY2", "DISPLAY3", "DISPLAY4"].iter().map(|s| s.to_string()).collect();
        assert_eq!(refresh_targets(&plan, "lz", &active), vec!["DISPLAY2".to_string()]);
        // 摘着（不在启用的屏里）就不刷新，交给重算去接回
        assert!(refresh_targets(&plan, "lz", &HashSet::new()).is_empty());
        let mut all = active.clone();
        all.insert("DISPLAY7".into());
        assert_eq!(refresh_targets(&plan, "lz", &all), vec!["DISPLAY2".to_string(), "DISPLAY7".to_string()]);
        assert!(refresh_targets(&plan, "td", &["DISPLAY5".to_string()].into()).is_empty());
    }
}

#[cfg(test)]
mod inputs_tests {
    use super::Inputs;
    use crate::monitor::Link;

    /// 12-24 True_Dragon：走 DP 接 ASUS，「本机这一路」却记着 0x1111（走 HDMI 那台读到的原样值），
    /// 摘屏时读到自己的 DP（0x0F）反倒当成了别的电脑那一路。和本机接口对不上的原样读数不能当本机这一路
    #[test]
    fn a_reading_taken_over_another_kind_of_port_is_not_mine() {
        let e = Inputs { here: Some(0x1111), away: Some(15), sure: true };
        assert_eq!(e.usable(Some(Link::Dp), false).0, None);
        assert_eq!(e.usable(Some(Link::Hdmi), false).0, Some(0x1111), "HDMI 接的那台照用");
        let dp = Inputs { here: Some(0x0F0F), away: None, sure: true };
        assert_eq!(dp.usable(Some(Link::Dp), false).0, Some(0x0F0F));
        let plain = Inputs { here: Some(15), away: Some(17), sure: true };
        assert_eq!(plain.usable(Some(Link::Dp), false).0, Some(15));
        assert_eq!(plain.usable(None, false).0, Some(15));
    }
}
