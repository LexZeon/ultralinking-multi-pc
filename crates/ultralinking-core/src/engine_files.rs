//! 引擎里拖放传文件那一部分。
//!
//! 拖过屏边：文件所在的那台在光标离开时认出「正拖着文件」（Mac 读拖放剪贴板，Windows 在光标下放一个
//! 接拖放的小窗口读出文件），把自己那边的拖放安全地结束在这个小窗口上（不会落到别的程序里），
//! 再把清单交给光标去的那台。那台在光标下用一个小窗口发起一次真正的系统拖放——松手落在哪、
//! 交给哪个程序，由那台的系统自己决定，所以位置天然准确，Finder、资源管理器、聊天窗口都能接。
//! 文件同时从来源那台另开加密数据连接去取；松手时还没取完，就先按住不放，取完再放下（屏幕下方有进度，Esc 取消）。
//!
//! 总览：把文件拖到某台电脑的画面上 → 那台先取完文件，再把光标移到画面里松手的那个点，在那里拖放一次。

use super::*;
use crate::files::{self, State};
use crate::input::DragProbe;
use crate::proto::{DragOffer, VERSION_FILES};

pub(super) struct Incoming {
    pub offer: DragOffer,
    /// 本机就是控制方（物理鼠标插在这台上）；否则是被控方，左键由控制方转来
    pub local: bool,
    pub dl: Option<files::Download>,
    pub ready: bool,
    /// 系统拖放已经从本机的小窗口发起
    pub session: bool,
    /// 已经松手了，但文件还没取完：等取完在这个位置放下
    pub pending_drop: Option<(i32, i32)>,
    /// 总览里拖来的：(发起的那台, x, y)。取完后在 (x, y) 拖放一次
    pub overview: Option<(String, i32, i32)>,
    pub done: u64,
    pub paths: Vec<PathBuf>,
    /// 已经松手了却取不到文件，从什么时候开始的
    pub stuck: Option<Instant>,
    /// 第几次系统拖放。同一批文件被拖出去又拖回来时编号相同，靠它分清是哪一次结束了
    pub turn: u64,
    /// 真的放开左键让系统放下的时刻
    pub let_go: Option<Instant>,
}

/// 放开左键后，系统这么久还没说拖放结束，就不再等（记录收掉，免得影响下一次拖放）
const END_WAIT: Duration = Duration::from_secs(10);

/// 松手后光标定在原处等文件。连不上超过这么久就算了，不能把鼠标一直定住
const HOLD_STUCK: Duration = Duration::from_secs(3);

pub(super) struct FilesState {
    pub reg: Arc<files::Registry>,
    pub incoming: Option<Incoming>,
    turn: u64,
    /// 本机在总览里发出去的：编号 → 那台电脑
    pub out: HashMap<u64, String>,
    /// 最近的传输（`ultralinking transfers`、界面）
    pub recent: Vec<serde_json::Value>,
    /// 拖放每一步的诊断（status.drag），远程排查用
    pub trace: std::collections::VecDeque<String>,
}

impl FilesState {
    pub fn new(dir: &Path) -> FilesState {
        FilesState { reg: files::Registry::open(dir), incoming: None, turn: 0, out: HashMap::new(), recent: Vec::new(), trace: std::collections::VecDeque::new() }
    }
}

fn label(offer: &DragOffer) -> String {
    let tops = offer.tops();
    let first = tops.first().and_then(|&i| offer.items.get(i)).map(|i| i.rel.clone()).unwrap_or_default();
    if tops.len() > 1 {
        format!("{first} +{}", tops.len() - 1)
    } else {
        first
    }
}

impl Engine {
    /// 记一步拖放诊断（带时间），平台代码记下的那一步也一并收进来
    pub(super) fn dtrace(&mut self, what: impl AsRef<str>) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() % 100_000_000).unwrap_or(0);
        let note = std::mem::take(&mut *crate::input::DRAG_NOTE.lock().unwrap());
        let tr = &mut self.files.trace;
        if !note.is_empty() {
            tr.push_back(format!("{t} {note}"));
        }
        tr.push_back(format!("{t} {}", what.as_ref()));
        while tr.len() > 16 {
            tr.pop_front();
        }
    }

    pub(super) fn files_sync_trusted(&self) {
        self.files.reg.set_trusted(self.trusted.keys().cloned());
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn xfer_notice(&mut self, id: u64, dev: &str, label: String, done: u64, total: u64, state: State, incoming: bool, reason: &str) {
        let name = self.name_of(dev);
        let v = serde_json::json!({ "id": id, "dev": dev, "name": name, "label": label, "done": done, "total": total, "state": state, "incoming": incoming, "reason": reason });
        self.files.recent.retain(|x| x.get("id").and_then(|i| i.as_u64()) != Some(id));
        self.files.recent.insert(0, v);
        self.files.recent.truncate(10);
        self.notify(Notice::Transfer { id, dev: dev.to_string(), name, label, done, total, state, incoming, reason: reason.to_string() });
    }

    fn incoming_notice(&mut self, state: State, reason: &str) {
        let Some(inc) = &self.files.incoming else { return };
        if inc.offer.src == self.me.id && inc.overview.is_none() {
            return; // 本机自己的文件拖回来了：没有在收什么，和平常拖文件一样不提示
        }
        let (id, src, l, done, total) = (inc.offer.id, inc.offer.src.clone(), label(&inc.offer), inc.done, inc.offer.total());
        self.xfer_notice(id, &src, l, done, total, state, true, reason);
    }

    /// 登记本机的文件，清单里带上本机的监听端口
    fn offer_here(&self, paths: &[PathBuf]) -> Result<DragOffer, String> {
        let mut o = self.files.reg.offer(&self.me.id, paths)?;
        o.port = self.port;
        Ok(o)
    }

    /// 来源那台的局域网地址（数据连接只走局域网）
    pub(super) fn src_addrs(&self, src: &str, port: u16) -> Vec<SocketAddr> {
        let mut v: Vec<SocketAddr> = Vec::new();
        if let (Some(Via::Lan(a)), true) = (self.via(src), port != 0) {
            v.push(SocketAddr::new(a.ip(), port));
        }
        if let Some(f) = self.found.get(src) {
            v.extend(f.addrs.iter().copied());
        }
        if let Some(r) = self.trusted.get(src) {
            v.extend(r.addrs.iter().filter_map(|a| a.parse::<SocketAddr>().ok()));
        }
        if let Some(Via::Lan(a)) = self.via(src) {
            v.push(SocketAddr::new(a.ip(), DEFAULT_PORT));
            if self.sessions.get(src).and_then(|c| self.conns.get(c)).is_some_and(|c| c.dialed) {
                v.insert(0, a);
            }
        }
        let mut seen = HashSet::new();
        v.retain(|a| seen.insert(*a));
        v
    }

    /// 准备好要交给系统拖放的文件：来源是本机就用原文件，否则建收件夹并开始取
    fn prepare(&mut self, offer: &DragOffer) -> Result<(Vec<PathBuf>, Option<files::Download>), String> {
        if offer.src == self.me.id {
            return self.files.reg.local_tops(offer).map(|p| (p, None)).ok_or_else(|| "expired".into());
        }
        if self.peer_version(&offer.src).is_none_or(|v| v < VERSION_FILES) {
            return Err("offline".into());
        }
        let addrs = self.src_addrs(&offer.src, offer.port);
        if addrs.is_empty() {
            return Err("noNetwork".into());
        }
        let paths = files::stage(&self.cfg.dir, offer)?;
        let tx = self.ev_tx.clone();
        let dl = files::download(&self.cfg.dir, self.private.clone(), offer.clone(), addrs, move |p| {
            let _ = tx.send(Ev::Xfer(p));
        });
        Ok((paths, Some(dl)))
    }

    /// 有文件正在本机和别的电脑之间传：这时别重启安装更新
    pub(super) fn files_moving(&self) -> bool {
        self.files.reg.sending() || self.files.incoming.as_ref().is_some_and(|i| !i.ready) || self.clip_fetching()
    }

    /// 最近一次给界面的状态是不是「这次传完了/停了」
    fn xfer_closed(&self, id: u64) -> bool {
        let last = self.files.recent.iter().find(|v| v.get("id").and_then(|i| i.as_u64()) == Some(id));
        last.and_then(|v| v.get("state")).and_then(|s| s.as_str()).is_some_and(|s| matches!(s, "dropped" | "cancelled" | "failed"))
    }

    /// 不管系统拖放，只把本机这边的记录收掉（停下载、放开左键的拦截）。
    /// 从这里起不会再有进度：界面还停在「正在接收」的话，在这里统一告诉它结束了，不管是哪条路走到这里的
    pub(super) fn drop_incoming(&mut self) -> Option<Incoming> {
        let inc = self.files.incoming.take()?;
        if let Some(dl) = &inc.dl {
            if !inc.ready {
                dl.cancel();
            }
        }
        if inc.local {
            self.hub.set_hold_up(false);
        }
        let (id, src, total) = (inc.offer.id, inc.offer.src.clone(), inc.offer.total());
        if !self.xfer_closed(id) && (src != self.me.id || inc.overview.is_some()) {
            self.xfer_notice(id, &src, label(&inc.offer), inc.done, total, State::Cancelled, true, "gone");
            if let Some((by, _, _)) = inc.overview.as_ref().filter(|(by, _, _)| *by != self.me.id) {
                self.send(by, Msg::XferState { id, done: inc.done, total, state: State::Cancelled as u8, reason: String::new() });
            }
        }
        Some(inc)
    }

    /// 新的拖放要开始了：前一个还没结束就先结束掉，系统里同一时间只能有一次拖放
    fn replace_incoming(&mut self) {
        let Some(old) = self.drop_incoming() else { return };
        log::info!("新的拖放进来，前一个（{}）作废", old.offer.id);
        if old.session {
            self.cfg.platform.drag_cancel();
            if !old.local {
                self.injector.forget_button(0);
            }
        }
    }

    /// 每个 tick：放开左键后系统一直没说结束的，收掉
    pub(super) fn files_tick(&mut self) {
        if self.files.incoming.as_ref().is_some_and(|i| i.let_go.is_some_and(|t| t.elapsed() > END_WAIT)) {
            log::warn!("放开左键 {} 秒了，系统还没说拖放结束：不等了", END_WAIT.as_secs());
            self.drop_incoming();
        }
    }

    /// 光标拖着文件进了本机（被控方：控制方转来的 DragIn；控制方自己：别的电脑拖回来的）
    pub(super) fn begin_incoming(&mut self, offer: DragOffer, local: bool) {
        self.replace_incoming();
        let (x, y) = if local { self.cfg.platform.cursor() } else { self.injector.pos() };
        let (id, src) = (offer.id, offer.src.clone());
        let (paths, dl) = match self.prepare(&offer) {
            Ok(v) => v,
            Err(e) => {
                self.xfer_notice(id, &src, label(&offer), 0, offer.total(), State::Failed, true, &e);
                return;
            }
        };
        let ready = dl.is_none();
        self.files.turn += 1;
        let turn = self.files.turn;
        let tx = self.ev_tx.clone();
        let ok = self.cfg.platform.drag_source(paths.clone(), x, y, ready, Box::new(move |dropped| {
            let _ = tx.send(Ev::DragEnded { id, turn, dropped });
        }));
        self.dtrace(format!("DragIn {id}: source window at {x},{y} {}, files {}", if ok { "ok" } else { "FAILED" }, if ready { "local" } else { "fetching" }));
        if !ok {
            if let Some(dl) = dl {
                dl.cancel();
            }
            self.xfer_notice(id, &src, label(&offer), 0, offer.total(), State::Failed, true, "unsupported");
            return;
        }
        // 按下左键：落在刚放到光标下的小窗口上，它由此发起系统拖放
        if local {
            self.cfg.platform.drag_press(x, y);
            self.hub.set_hold_up(true);
        } else {
            self.injector.button(0, true);
        }
        log::info!("拖着 {} 进了本机（{}）", label(&offer), if ready { "文件就在本机" } else { "开始取文件" });
        self.files.incoming = Some(Incoming { offer, local, dl, ready, session: true, pending_drop: None, overview: None, done: 0, paths, stuck: None, turn, let_go: None });
        self.incoming_notice(if ready { State::Done } else { State::Receiving }, "");
    }

    /// 本机屏边推出去的时候左键按着：认出拖着的文件，把本机这边的拖放安全结束，返回要交给下一台的清单
    fn take_drag_here(&mut self, local: bool) -> Option<DragOffer> {
        let carried = self.files.incoming.as_ref().filter(|i| i.session && i.local == local && i.overview.is_none()).map(|i| i.offer.clone());
        if carried.is_none() && self.drag_none {
            return None; // 这次按住已经查过，拖的不是文件
        }
        if let Some(o) = carried {
            // 本机拖着的本来就是别处来的文件（或拖回来的）：拖放是我们发起的，直接结束它，照原样交下去
            // （下一台直接从来源取）。不能靠探测：刚进来就走时拖放还没真正开始，探不到，左键就一直按着、
            // 之后还可能自己开始，和下一次混在一起
            self.dtrace(format!("edge: carrying offer {}", o.id));
            self.drop_incoming();
            self.cfg.platform.drag_cancel();
            return Some(o);
        }
        let probe = self.cfg.platform.drag_probe();
        let what = match &probe {
            DragProbe::Drag(p) => format!("edge: probe found {} files", p.len()),
            DragProbe::None => "edge: probe found no file drag".into(),
        };
        self.dtrace(what);
        let offer = match probe {
            DragProbe::Drag(p) if !p.is_empty() => match self.offer_here(&p) {
                Ok(o) => Some(o),
                Err(e) => {
                    log::warn!("拖着的文件读不了：{e}");
                    None
                }
            },
            _ => None,
        };
        if offer.is_none() {
            self.drag_none = true;
        }
        offer
    }

    /// 控制方：光标拖着东西从本机屏边过去了（已经交给 focus 那台）
    pub(super) fn drag_crossed_local(&mut self) {
        if !self.hub.is_down(0) {
            return;
        }
        self.dtrace("crossed with left button down");
        let Some(offer) = self.take_drag_here(true) else {
            self.drop_held_left_local();
            return;
        };
        let Focus::Remote { peer, .. } = &self.focus else { return };
        let peer = peer.clone();
        if self.peer_version(&peer).is_none_or(|v| v < VERSION_FILES) {
            self.xfer_notice(offer.id, &peer, label(&offer), 0, offer.total(), State::Failed, false, "oldVersion");
            return;
        }
        // 物理左键松开时要交给那台（它在那里放下），不再还给本机
        self.hub.adopt_button(0);
        self.dtrace(format!("sent DragIn {} to {peer}", offer.id));
        self.send(&peer, Msg::DragIn { offer });
    }

    /// 控制方：左键按着从本机屏边出去了，拖的不是文件（拖窗口、选文字）：在出去的那一点就地松开，
    /// 窗口停在屏边，不会粘着停放的光标跳到屏中间；物理左键之后松开时吞掉，不给任何一台
    fn drop_held_left_local(&mut self) {
        let Focus::Remote { exit, .. } = &self.focus else { return };
        let (x, y) = *exit;
        self.dtrace("edge: no file drag, left button released at the edge");
        self.cfg.platform.warp(x, y);
        self.cfg.platform.inject_button(0, false, x, y);
        self.cfg.platform.grab(x, y);
        self.hub.swallow_up(0);
        self.set_park(None);
    }

    /// 被控方：光标要从本机屏边出去了，左键按着 → 返回拖着的文件（随 Leave 之后发给控制方）
    pub(super) fn drag_leaving_here(&mut self) -> Option<DragOffer> {
        if !self.injector.left_down() {
            return None;
        }
        let had_session = self.files.incoming.as_ref().is_some_and(|i| i.session && !i.local);
        let offer = self.take_drag_here(false);
        if offer.is_none() && !had_session {
            // 拖的是窗口、选的文字这类：在屏边就地松开（窗口停在屏边），不带着左键去别的电脑
            self.dtrace("edge: no file drag, left button released here");
            self.injector.button(0, false);
            return None;
        }
        if offer.is_some() || had_session {
            // 本机的拖放已经在小窗口上结束（放开了左键），控制方随后的 Release 不要再松一次
            self.injector.forget_button(0);
        }
        offer
    }

    /// 控制方：被控的那台说光标拖着文件离开了它
    pub(super) fn on_drag_out(&mut self, from: &str, offer: DragOffer) {
        if !self.hub.is_down(0) {
            return; // 已经松手了
        }
        match &self.focus {
            Focus::Remote { peer, .. } if peer != from => {
                let peer = peer.clone();
                if self.peer_version(&peer).is_some_and(|v| v >= VERSION_FILES) {
                    self.send(&peer, Msg::DragIn { offer });
                } else {
                    self.xfer_notice(offer.id, &peer, label(&offer), 0, offer.total(), State::Failed, false, "oldVersion");
                }
            }
            Focus::Local => self.begin_incoming(offer, true),
            _ => {}
        }
    }

    /// 被控方收到控制方转来的左键松开：拖着文件且还没取完 → 先不放，取完再放。返回 true 表示已处理
    pub(super) fn drag_button_up(&mut self) -> bool {
        let Some(inc) = self.files.incoming.as_mut().filter(|i| i.session && !i.local) else { return false };
        if inc.ready {
            inc.let_go = Some(Instant::now());
            self.dtrace("button up: dropping now");
            return false; // 照常松开：系统在这里放下
        }
        inc.pending_drop = Some(self.injector.pos());
        self.incoming_notice(State::Receiving, "waitDrop");
        true
    }

    /// 等着放下的时候光标不动（放在松手的位置）
    pub(super) fn drag_holding(&self) -> bool {
        self.files.incoming.as_ref().is_some_and(|i| i.pending_drop.is_some())
    }

    /// 控制方：本机物理左键在拖着文件时松开了（钩子先拦下）
    pub(super) fn local_drop_release(&mut self) {
        let Some(inc) = self.files.incoming.as_mut().filter(|i| i.local) else {
            self.hub.set_hold_up(false);
            let (x, y) = self.cfg.platform.cursor();
            self.cfg.platform.inject_button(0, false, x, y);
            return;
        };
        let p = self.cfg.platform.cursor();
        if inc.ready {
            inc.let_go = Some(Instant::now());
            self.hub.set_hold_up(false);
            self.cfg.platform.inject_button(0, false, p.0, p.1);
        } else {
            inc.pending_drop = Some(p);
            self.incoming_notice(State::Receiving, "waitDrop");
        }
    }

    /// 被控方收到 Release（急停）、或者控制方断线：拖着文件就先取消系统拖放，免得松键时把半截文件放下去
    pub(super) fn drag_abort(&mut self, state: State, reason: &str) {
        let Some(inc) = self.files.incoming.as_ref() else { return };
        if inc.local || !inc.session {
            return;
        }
        self.incoming_notice(state, reason);
        self.drop_incoming();
        self.cfg.platform.drag_cancel();
        self.injector.forget_button(0); // 上面已经放开了
    }

    /// 来源那台断线了：马上告诉界面在等它回来，不等数据连接自己超时。下载会一直重连，回来了就接着传
    pub(super) fn files_lost_peer(&mut self, peer: &str) {
        if self.files.incoming.as_ref().is_some_and(|i| !i.ready && i.offer.src == peer) {
            self.incoming_notice(State::Retrying, "offline");
        }
        // 本机发给它的（总览）：它那边的进度不会再来了
        let gone: Vec<u64> = self.files.out.iter().filter(|(_, d)| *d == peer).map(|(id, _)| *id).collect();
        for id in gone {
            self.files.out.remove(&id);
            if self.xfer_closed(id) {
                continue;
            }
            let v = self.files.recent.iter().find(|v| v["id"].as_u64() == Some(id)).cloned().unwrap_or_default();
            let l = v["label"].as_str().unwrap_or("").to_string();
            self.xfer_notice(id, peer, l, v["done"].as_u64().unwrap_or(0), v["total"].as_u64().unwrap_or(0), State::Failed, false, "offline");
        }
    }

    pub(super) fn on_xfer(&mut self, p: files::Progress) {
        if self.clip_xfer(&p) {
            return;
        }
        let p = self.give_up_if_stuck(p);
        let Some(inc) = self.files.incoming.as_mut().filter(|i| i.offer.id == p.id) else { return };
        inc.done = p.done;
        let overview = inc.overview.clone();
        if let Some((by, _, _)) = &overview {
            if by != &self.me.id {
                let m = Msg::XferState { id: p.id, done: p.done, total: p.total, state: p.state as u8, reason: p.reason.clone() };
                self.send(by, m);
            }
        }
        match p.state {
            State::Done => {
                let inc = self.files.incoming.as_mut().unwrap();
                inc.ready = true;
                inc.dl = None;
                if let Some((_, x, y)) = overview {
                    self.incoming_notice(State::Done, "");
                    self.overview_drop(x, y);
                    return;
                }
                let (pending, local) = (inc.pending_drop.take(), inc.local);
                if let Some((x, y)) = pending {
                    // 早就松手了：在松手的位置放下
                    self.files.incoming.as_mut().unwrap().let_go = Some(Instant::now());
                    if local {
                        self.hub.set_hold_up(false);
                        self.cfg.platform.warp(x, y);
                        self.cfg.platform.inject_button(0, false, x, y);
                    } else {
                        self.injector.button(0, false);
                    }
                }
                self.incoming_notice(State::Done, "");
            }
            State::Failed | State::Cancelled => {
                let inc = self.files.incoming.as_ref().unwrap();
                let (session, local, pending) = (inc.session, inc.local, inc.pending_drop.is_some());
                self.incoming_notice(p.state, &p.reason);
                self.drop_incoming();
                if session {
                    // 取消系统拖放（Esc），按着的左键也放开，不会把空文件放下去
                    if local {
                        self.cfg.platform.inject_key(keymap::ESC, true, &HashSet::new());
                        self.cfg.platform.inject_key(keymap::ESC, false, &HashSet::new());
                        if pending {
                            // 真鼠标的松开之前被拦下了，补一个，不然系统以为左键还按着
                            let (x, y) = self.cfg.platform.cursor();
                            self.cfg.platform.inject_button(0, false, x, y);
                        }
                    } else {
                        self.injector.key(keymap::ESC, true);
                        self.injector.key(keymap::ESC, false);
                        if pending {
                            self.injector.button(0, false);
                        }
                    }
                }
            }
            s => self.incoming_notice(s, &p.reason),
        }
    }

    /// 已经松手、光标定在原处等文件，却取不到：要人去那台点「允许」的马上算了（鼠标定着，人过不去），
    /// 连不上的等几秒。取到的部分留着，再拖一次接着传
    fn give_up_if_stuck(&mut self, mut p: files::Progress) -> files::Progress {
        let Some(inc) = self.files.incoming.as_mut().filter(|i| i.offer.id == p.id && i.pending_drop.is_some()) else { return p };
        if p.state != State::Retrying {
            inc.stuck = None;
            return p;
        }
        let since = *inc.stuck.get_or_insert_with(Instant::now);
        let permission = p.reason == "permission";
        if permission || since.elapsed() >= HOLD_STUCK {
            if let Some(dl) = &inc.dl {
                dl.cancel();
            }
            p.state = State::Failed;
            if permission {
                p.reason = "permissionAgain".into();
            }
        }
        p
    }

    /// 系统拖放结束了（放下了，或者取消了）
    pub(super) fn on_drag_ended(&mut self, id: u64, turn: u64, dropped: bool) {
        self.dtrace(format!("drag {id} ended, dropped={dropped}"));
        let Some(inc) = self.files.incoming.as_mut().filter(|i| i.offer.id == id && i.turn == turn && i.session) else { return };
        inc.session = false;
        let pending = inc.pending_drop.take().is_some();
        let (local, overview) = (inc.local, inc.overview.clone());
        if pending {
            // Esc 取消时左键还在「按着」（我们没放）：放开
            if local {
                let (x, y) = self.cfg.platform.cursor();
                self.cfg.platform.inject_button(0, false, x, y);
            } else {
                self.injector.button(0, false);
            }
        }
        let state = if dropped { State::Dropped } else { State::Cancelled };
        if let Some((by, _, _)) = &overview {
            let total = inc.offer.total();
            self.send(by, Msg::XferState { id, done: total, total, state: state as u8, reason: String::new() });
        }
        let own = self.files.incoming.as_ref().is_some_and(|i| i.offer.src == self.me.id);
        // 本机原文件被「移动」走时，Windows 报的也是「没放下」，分不清，只说结束了
        log::info!("拖放 {id} {}", if dropped { "放下了" } else if own { "结束了" } else { "取消了" });
        self.incoming_notice(state, "");
        self.drop_incoming();
    }

    // —— 总览 ——

    /// 本机界面：把这些文件放到 dev 的 display 上 (nx, ny) 处（0..1）
    pub(super) fn drop_files(&mut self, dev: String, display: String, nx: f32, ny: f32, paths: Vec<PathBuf>) -> serde_json::Value {
        let ds = if dev == self.me.id { self.me.displays.clone() } else { self.trusted.get(&dev).map(|p| p.displays.clone()).unwrap_or_default() };
        let Some(d) = ds.iter().find(|d| d.id == display).or(ds.first()).cloned() else {
            return serde_json::json!({ "ok": false, "error": "noDisplay" });
        };
        let x = d.x + (nx.clamp(0.0, 0.9999) * d.width as f32) as i32;
        let y = d.y + (ny.clamp(0.0, 0.9999) * d.height as f32) as i32;
        let offer = match self.offer_here(&paths) {
            Ok(o) => o,
            Err(e) => return serde_json::json!({ "ok": false, "error": e }),
        };
        let id = offer.id;
        if dev == self.me.id {
            self.begin_overview(offer, self.me.id.clone(), x, y);
            return serde_json::json!({ "ok": true, "id": id });
        }
        if self.peer_version(&dev).is_none_or(|v| v < VERSION_FILES) {
            return serde_json::json!({ "ok": false, "error": if self.sessions.contains_key(&dev) { "oldVersion" } else { "offline" } });
        }
        let (l, total) = (label(&offer), offer.total());
        self.send(&dev, Msg::DropAt { offer, display: d.id.clone(), x, y });
        self.files.out.insert(id, dev.clone());
        self.xfer_notice(id, &dev, l, 0, total, State::Receiving, false, "");
        serde_json::json!({ "ok": true, "id": id, "x": x, "y": y })
    }

    /// 别的电脑（或本机界面）要在本机 (x, y) 放下这些文件
    pub(super) fn begin_overview(&mut self, offer: DragOffer, by: String, x: i32, y: i32) {
        if by != self.me.id && !self.collab {
            self.send(&by, Msg::XferState { id: offer.id, done: 0, total: offer.total(), state: State::Failed as u8, reason: "collabOff".into() });
            return;
        }
        self.replace_incoming();
        let (id, src) = (offer.id, offer.src.clone());
        let (paths, dl) = match self.prepare(&offer) {
            Ok(v) => v,
            Err(e) => {
                self.send(&by, Msg::XferState { id, done: 0, total: offer.total(), state: State::Failed as u8, reason: e.clone() });
                self.xfer_notice(id, &src, label(&offer), 0, offer.total(), State::Failed, true, &e);
                return;
            }
        };
        let ready = dl.is_none();
        self.files.incoming = Some(Incoming { offer, local: false, dl, ready, session: false, pending_drop: None, overview: Some((by, x, y)), done: 0, paths, stuck: None, turn: 0, let_go: None });
        if ready {
            self.overview_drop(x, y);
        } else {
            self.incoming_notice(State::Receiving, "");
        }
    }

    /// 文件都在本机了：把光标移到 (x, y)，在那里拖放一次
    fn overview_drop(&mut self, x: i32, y: i32) {
        self.files.turn += 1;
        let turn = self.files.turn;
        let Some(inc) = self.files.incoming.as_mut() else { return };
        inc.turn = turn;
        let id = inc.offer.id;
        let tx = self.ev_tx.clone();
        let p = self.cfg.platform.clone();
        p.inject_move(x, y, 0, 0, 0);
        if !p.drag_source(inc.paths.clone(), x, y, false, Box::new(move |dropped| {
            let _ = tx.send(Ev::DragEnded { id, turn, dropped });
        })) {
            inc.session = true;
            self.on_drag_ended(id, turn, false);
            return;
        }
        inc.session = true;
        tokio::spawn(async move {
            p.inject_button(0, true, x, y);
            tokio::time::sleep(Duration::from_millis(120)).await;
            for (dx, dy) in [(3, 2), (6, 4), (3, 2), (0, 0)] {
                p.inject_move(x + dx, y + dy, dx, dy, 1);
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            p.inject_button(0, false, x, y);
        });
    }

    /// 发起的一方收到进度
    pub(super) fn on_xfer_state(&mut self, peer: &str, id: u64, done: u64, total: u64, state: u8, reason: String) {
        if self.files.out.get(&id).map(String::as_str) != Some(peer) {
            return;
        }
        let state = State::from_u8(state);
        let l = self.files.recent.iter().find(|v| v.get("id").and_then(|i| i.as_u64()) == Some(id)).and_then(|v| v.get("label")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        if state.finished() && state != State::Done {
            self.files.out.remove(&id);
        }
        self.xfer_notice(id, peer, l, done, total, state, false, &reason);
    }

    pub(super) fn cancel_xfer(&mut self, id: u64, from: Option<&str>) {
        if let Some(dev) = self.files.out.get(&id).cloned() {
            if from.is_none() {
                self.send(&dev, Msg::XferCancel { id });
            }
        }
        let matches = self.files.incoming.as_ref().is_some_and(|i| i.offer.id == id);
        if matches {
            let inc = self.files.incoming.as_ref().unwrap();
            if let (Some(f), Some((by, _, _))) = (from, &inc.overview) {
                if f != by && f != inc.offer.src {
                    return;
                }
            }
            if let Some(dl) = &inc.dl {
                dl.cancel();
                // 任务当场就停了，不会自己报：走和别的结束一样的收尾（取消系统拖放、放开左键、关提示）
                let p = files::Progress { id, done: inc.done, total: inc.offer.total(), state: State::Cancelled, reason: String::new() };
                self.on_xfer(p);
            } else if !inc.session {
                self.incoming_notice(State::Cancelled, "");
                self.drop_incoming();
            }
        }
    }

    pub(super) fn transfers(&self) -> serde_json::Value {
        serde_json::json!({ "ok": true, "transfers": self.files.recent, "sentBytes": self.files.reg.sent.load(std::sync::atomic::Ordering::Relaxed) })
    }
}
