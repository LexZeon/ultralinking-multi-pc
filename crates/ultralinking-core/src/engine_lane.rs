//! 引擎里键鼠消息的次序和多路去重（协议 26 起）。
//!
//! 局域网（TCP）是主路，同一条消息还从 UDP 和蓝牙热备用各抄一份，先到的用、后到的丢。以前只抄鼠标位移，
//! 点击、滚轮、按键、过边只走 TCP：Wi-Fi 卡住时只要前面有一下点击没到，后面从蓝牙到了的位移也得干等，光标就停住。
//! 现在键鼠消息都抄（InCopy），各带自己的序号，收方按序号接上、不重不漏不乱序。
//!
//! 次序只数键鼠消息（ordered）。剪贴板另数（clips）：按键要等它前面的剪贴板内容到了才用（不然粘出旧内容），
//! 移动、点击不等。画面、权限、排列这些和键鼠没有先后关系，不数。
//!
//! 收方把移动真正注入之后回 MvAck（移动反馈）：发方据此知道对方光标有没有跟上，以及慢在路上还是慢在对方。

use super::*;
use std::collections::{BTreeMap, VecDeque};

/// 移动反馈最多多久回一次
const ACK_EVERY: Duration = Duration::from_millis(50);
/// 反馈晚于这么久就记一笔
const ACK_LATE_MS: f32 = 200.0;
/// 先到、还接不上的消息最多留几条（正常只有个位数）
const EARLY_MAX: usize = 512;

/// 和鼠标位移要保持先后的消息
pub(super) fn ordered(m: &Msg) -> bool {
    mirrored(m)
        || matches!(
            m,
            Msg::DragIn { .. } | Msg::DragOut { .. } | Msg::DropAt { .. } | Msg::Agent { .. } | Msg::AgentStop | Msg::Paste { .. } | Msg::ClipboardGet | Msg::AsciiInput { .. } | Msg::Nop { clip: false }
        )
}

/// 从 UDP、蓝牙也抄一份的：都很小，晚到一下手上就感觉得到
fn mirrored(m: &Msg) -> bool {
    matches!(
        m,
        Msg::Enter { .. }
            | Msg::EnterHere
            | Msg::Button { .. }
            | Msg::Wheel { .. }
            | Msg::Key { .. }
            | Msg::Point { .. }
            | Msg::Release
            | Msg::Leave { .. }
            | Msg::Reject
            | Msg::PointerHere
            | Msg::KeyboardHere
            | Msg::KeyboardGone
            | Msg::Switch(_)
    )
}

/// 会改对方剪贴板的
pub(super) fn clip(m: &Msg) -> bool {
    matches!(m, Msg::Clipboard { .. } | Msg::Clip(_) | Msg::Nop { clip: true })
}

/// 连接标记：两头从同一次握手算出来，副本凭它认是哪条连接的
pub(super) fn tag(hh: &[u8]) -> u32 {
    hh.iter().take(4).fold(0, |a, b| (a << 8) | *b as u32)
}

struct Early {
    clips: u32,
    mv: (u32, f64, f64),
    msg: Msg,
    path: MvPath,
    at: Instant,
}

/// 收方：一条连接上键鼠消息用到哪了
#[derive(Default)]
pub(super) struct Order {
    pub(super) k: u32,
    /// 已经用过的位移：序号、累计 x、累计 y
    pub(super) mv: (u32, f64, f64),
    /// 已经用过的键鼠消息数（和对方的 Mv.b 对照）
    pub(super) applied: u32,
    /// 其中从 TCP 收到过几条
    tcp: u32,
    clips: u32,
    /// 副本先到了、前面还缺的
    early: BTreeMap<u32, Early>,
    /// 位移先到了、前面的键鼠消息还缺：留最新的一份，接上就用
    held: Option<(u32, u32, f64, f64, MvPath, Instant)>,
    ack_at: Option<Instant>,
    ack_due: bool,
}

impl Order {
    pub(super) fn new(hh: &[u8]) -> Order {
        Order { k: tag(hh), ..Default::default() }
    }
}

/// 哪份 Order：连接自己的，或者它接班的那条旧连接留下的
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Slot {
    conn: u64,
    prev: bool,
}

/// 发方：发出去还没得到反馈的移动，和最近一次反馈
#[derive(Default)]
pub(super) struct Sent {
    q: VecDeque<(u32, u32, Instant)>,
    pub(super) fb: Feedback,
}

#[derive(Default, Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Feedback {
    pub name: String,
    /// 最近一次：从本机发出到知道对方光标动了
    pub ms: Option<f32>,
    /// 其中对方收到之后隔多久才注入（大 = 那台忙）
    pub busy_ms: u16,
    /// 对方读回系统光标，跟上了没有
    pub moved: bool,
    pub max_ms: f32,
    /// 反馈晚了的次数：慢在路上 / 慢在对方
    pub late_net: u64,
    pub late_busy: u64,
    /// 对方说注入了、但系统光标没跟上的次数
    pub not_moved: u64,
    /// 最早一次还没得到反馈的移动已经等了多久
    pub waiting_ms: Option<u64>,
}

impl Sent {
    fn push(&mut self, s: u32, o: u32) {
        if self.q.len() < 512 {
            self.q.push_back((s, o, Instant::now()));
        }
    }
    /// 收到反馈：返回这次是不是晚了
    fn ack(&mut self, s: u32, o: u32, busy: u16, moved: bool) -> bool {
        let mut last = None;
        while let Some(&(a, b, t)) = self.q.front() {
            if a > s || b > o {
                break;
            }
            last = Some(t);
            self.q.pop_front();
        }
        let Some(t) = last else { return false }; // 另一条路上的同一份反馈
        let ms = t.elapsed().as_secs_f32() * 1000.0;
        let f = &mut self.fb;
        f.ms = Some(ms);
        f.busy_ms = busy;
        f.moved = moved;
        f.max_ms = f.max_ms.max(ms);
        if !moved {
            f.not_moved += 1;
        }
        let late = ms > ACK_LATE_MS;
        if late && busy as f32 > ms / 2.0 {
            f.late_busy += 1;
        } else if late {
            f.late_net += 1;
        }
        late
    }
}

pub(super) type SentRef = Arc<Mutex<Sent>>;

/// 发送任务里给消息编号、抄副本（只给版本 ≥ 26 的对方用）
pub(super) struct Stamper {
    pub(super) k: u32,
    pub(super) udp: UdpSlot,
    pub(super) mirror: MirrorSlot,
    pub(super) sent: SentRef,
    pub(super) ord: u32,
    pub(super) clips: u32,
    pub(super) seq: u32,
    pub(super) cum: (f64, f64),
}

impl Stamper {
    fn copy(&self, udp: Option<&Msg>, bt: Msg) {
        if let Some(u) = self.udp.lock().unwrap().as_ref() {
            u.send(udp.unwrap_or(&bt));
        }
        if let Some(t) = self.mirror.lock().unwrap().as_ref() {
            let _ = t.send(bt);
        }
    }

    pub(super) fn stamp(&mut self, m: Msg) -> Msg {
        match m {
            Msg::Motion { dx, dy } => {
                self.seq = self.seq.wrapping_add(1);
                self.cum = (self.cum.0 + dx as f64, self.cum.1 + dy as f64);
                let (s, b, (x, y)) = (self.seq, self.ord, self.cum);
                self.sent.lock().unwrap().push(s, b);
                let m = Msg::Mv { s, b, x, y };
                self.copy(Some(&m), Msg::MvCopy { k: self.k, s, b, x, y });
                m
            }
            m if ordered(&m) => {
                self.ord = self.ord.wrapping_add(1);
                if matches!(m, Msg::Enter { .. } | Msg::Point { .. }) {
                    self.sent.lock().unwrap().push(self.seq, self.ord);
                }
                if matches!(m, Msg::Release) {
                    self.sent.lock().unwrap().q.clear();
                }
                if mirrored(&m) {
                    self.copy(None, Msg::InCopy { k: self.k, o: self.ord, n: self.clips, s: self.seq, x: self.cum.0, y: self.cum.1, m: Box::new(m.clone()) });
                }
                m
            }
            m => {
                if clip(&m) {
                    self.clips = self.clips.wrapping_add(1);
                }
                m
            }
        }
    }
}

impl Engine {
    fn order(&mut self, t: Slot) -> Option<&mut Order> {
        let c = self.conns.get_mut(&t.conn)?;
        if t.prev {
            c.prev.as_deref_mut()
        } else {
            Some(&mut c.ord)
        }
    }

    /// 从 conn 上来的副本是哪条连接的。局域网先断、本机已经换到蓝牙时，对方可能还在往旧连接发，
    /// 副本从蓝牙到了照样要用：旧连接的次序留在 prev 里
    fn slot_of(&self, conn: u64, k: u32) -> Option<Slot> {
        let c = self.conns.get(&conn)?;
        for id in [self.sessions.get(&c.peer), self.standby.get(&c.peer)].into_iter().flatten() {
            if self.conns.get(id).is_some_and(|c| c.version >= VERSION_LANE && c.ord.k == k) {
                return Some(Slot { conn: *id, prev: false });
            }
        }
        c.prev.as_ref().filter(|p| p.k == k).map(|_| Slot { conn, prev: true })
    }

    /// 副本和反馈（不属于自己这条连接的次序）。返回 false = 不是这一类
    pub(super) fn lane_copy(&mut self, conn: u64, msg: &Msg, path: MvPath, at: Instant) -> bool {
        match msg {
            Msg::MvCopy { k, s, b, x, y } => {
                if let Some(t) = self.slot_of(conn, *k) {
                    self.lane_mv(t, *s, *b, *x, *y, path, at);
                }
            }
            Msg::InCopy { k, o, n, s, x, y, m } => {
                if !mirrored(m) {
                    return true;
                }
                let Some(t) = self.slot_of(conn, *k) else { return true };
                let Some(q) = self.order(t) else { return true };
                if *o <= q.applied {
                    return true;
                }
                if q.early.len() < EARLY_MAX {
                    q.early.entry(*o).or_insert_with(|| Early { clips: *n, mv: (*s, *x, *y), msg: (**m).clone(), path, at });
                }
                if q.early.contains_key(&(q.applied + 1)) {
                    self.loop_stats.copy_first += 1;
                }
                self.lane_drain(t);
            }
            Msg::MvAck { k, s, o, q, moved } => {
                let Some(c) = self.slot_of(conn, *k).filter(|t| !t.prev).and_then(|t| self.conns.get(&t.conn)) else { return true };
                let (late, f) = {
                    let mut l = c.sent.lock().unwrap();
                    (l.ack(*s, *o, *q, *moved), l.fb.clone())
                };
                if late && self.lane_logged.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
                    self.lane_logged = Some(Instant::now());
                    let peer = c.peer.clone();
                    log::info!(
                        "移动反馈晚：{} {:.0}ms 才动，其中它自己处理 {}ms → {}；系统光标{}；累计 路上慢 {} 次、对方慢 {} 次",
                        self.name_of(&peer),
                        f.ms.unwrap_or(0.0),
                        q,
                        if *q as f32 > f.ms.unwrap_or(0.0) / 2.0 { "那台忙" } else { "路上慢" },
                        if *moved { "跟上了" } else { "没跟上" },
                        f.late_net,
                        f.late_busy
                    );
                }
            }
            _ => return false,
        }
        true
    }

    /// TCP（或已经当主连接的蓝牙）上直接来的消息：按次序用
    pub(super) fn lane_direct(&mut self, conn: u64, msg: Msg, at: Instant) {
        let t = Slot { conn, prev: false };
        let Some(c) = self.conns.get_mut(&conn) else { return };
        let peer = c.peer.clone();
        if let Msg::Mv { s, b, x, y } = msg {
            self.lane_mv(t, s, b, x, y, MvPath::Tcp, at);
        } else if ordered(&msg) {
            // 对方已经直接用这条了：旧连接的不会再来
            c.prev = None;
            c.ord.tcp += 1;
            if c.ord.tcp <= c.ord.applied {
                return; // 副本先到，已经用过
            }
            c.ord.applied = c.ord.tcp;
            let n = c.ord.tcp;
            c.ord.early.remove(&n);
            let want_ack = matches!(msg, Msg::Enter { .. } | Msg::Point { .. });
            self.apply(conn, peer, msg, at);
            if want_ack {
                self.lane_ack(t, at, true);
            }
            self.lane_drain(t);
        } else {
            let cl = clip(&msg);
            if cl {
                c.ord.clips += 1;
            }
            self.apply(conn, peer, msg, at);
            if cl {
                self.lane_drain(t);
            }
        }
    }

    fn lane_mv(&mut self, t: Slot, s: u32, b: u32, x: f64, y: f64, path: MvPath, at: Instant) {
        let Some(q) = self.order(t) else { return };
        if s <= q.mv.0 {
            if matches!(path, MvPath::Bt) {
                self.loop_stats.bt_late += 1;
            }
            return;
        }
        if b > q.applied {
            if q.held.is_none_or(|h| h.0 < s) {
                q.held = Some((s, b, x, y, path, at));
            }
            match path {
                MvPath::Bt => self.loop_stats.bt_held += 1,
                _ => self.loop_stats.udp_held += 1,
            }
            return;
        }
        let (dx, dy) = (x - q.mv.1, y - q.mv.2);
        q.mv = (s, x, y);
        let Some(peer) = self.conns.get(&t.conn).map(|c| c.peer.clone()) else { return };
        match path {
            MvPath::Udp => self.loop_stats.udp_first += 1,
            MvPath::Tcp => self.loop_stats.tcp_first += 1,
            MvPath::Bt => self.loop_stats.bt_first += 1,
        }
        self.motion_in(&peer, dx as f32, dy as f32);
        self.lane_ack(t, at, false);
    }

    /// 缺的补上了：把后面先到的依次用掉
    fn lane_drain(&mut self, t: Slot) {
        loop {
            let Some(q) = self.order(t) else { return };
            let next = q.applied + 1;
            while q.early.first_key_value().is_some_and(|(k, _)| *k < next) {
                q.early.pop_first();
            }
            let ready = q.early.first_key_value().is_some_and(|(k, e)| *k == next && (e.clips <= q.clips || !matches!(e.msg, Msg::Key { .. })));
            if !ready {
                break;
            }
            let (_, e) = q.early.pop_first().expect("上面看过");
            // 这条之前的移动可能正好丢了：先走到位再点
            let (s, x, y) = e.mv;
            self.lane_mv(t, s, 0, x, y, e.path, e.at);
            let Some(q) = self.order(t) else { return };
            q.applied = next;
            let Some(peer) = self.conns.get(&t.conn).map(|c| c.peer.clone()) else { return };
            let want_ack = matches!(e.msg, Msg::Enter { .. } | Msg::Point { .. });
            self.apply(t.conn, peer, e.msg, e.at);
            if want_ack {
                self.lane_ack(t, e.at, true);
            }
        }
        let Some(q) = self.order(t) else { return };
        if let Some((s, b, x, y, path, at)) = q.held.filter(|h| h.1 <= q.applied) {
            q.held = None;
            self.lane_mv(t, s, b, x, y, path, at);
        }
    }

    /// 注入完回一次反馈。隔得太近就攒着，过一会儿补回最后一次
    fn lane_ack(&mut self, t: Slot, at: Instant, now: bool) {
        let Some(q) = self.order(t) else { return };
        let wait = q.ack_at.map(|a| ACK_EVERY.saturating_sub(a.elapsed())).unwrap_or_default();
        if !wait.is_zero() && !now {
            if !q.ack_due {
                q.ack_due = true;
                let ev = self.ev_tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    let _ = ev.send(Ev::Cmd(Cmd::LaneAck(t)));
                });
            }
            return;
        }
        self.lane_ack_send(t, at.elapsed());
    }

    pub(super) fn lane_ack_due(&mut self, t: Slot) {
        let Some(q) = self.order(t) else { return };
        if q.ack_due {
            self.lane_ack_send(t, Duration::ZERO);
        }
    }

    fn lane_ack_send(&mut self, t: Slot, busy: Duration) {
        let peer = match self.conns.get(&t.conn) {
            Some(c) => c.peer.clone(),
            None => return,
        };
        // 系统光标读回来：到了注入点（差几个像素算到了），或者比上次反馈时动了
        let cur = self.injector.system_cursor();
        let pos = self.injector.pos();
        let near = (cur.0 - pos.0).abs() <= 3 && (cur.1 - pos.1).abs() <= 3;
        let moved = self.controlled_by.as_deref() != Some(&peer) || near || self.lane_cursor.replace(cur).is_some_and(|c| c != cur);
        self.lane_cursor = Some(cur);
        let Some(q) = self.order(t) else { return };
        q.ack_at = Some(Instant::now());
        q.ack_due = false;
        let m = Msg::MvAck { k: q.k, s: q.mv.0, o: q.applied, q: busy.as_millis().min(u16::MAX as u128) as u16, moved };
        let Some(c) = self.conns.get(&t.conn) else { return };
        if let Some(u) = c.udp.lock().unwrap().as_ref() {
            u.send(&m);
        }
        if self.bt_race && !c.via.is_bluetooth() {
            if let Some(b) = self.standby.get(&peer).and_then(|b| self.conns.get(b)) {
                let _ = b.tx.send(m.clone());
            }
        }
        let _ = c.tx.send(m);
    }

    /// 发给这台的过边、移动，最早一次还没得到反馈的等了多久。老版本没有反馈：一直是 None
    pub(super) fn lane_waiting(&self, peer: &str) -> Option<Duration> {
        let c = self.sessions.get(peer).and_then(|c| self.conns.get(c)).filter(|c| c.version >= VERSION_LANE)?;
        let l = c.sent.lock().unwrap();
        l.q.front().map(|x| x.2.elapsed())
    }

    /// 给 status：每台的移动反馈
    pub(super) fn lane_status(&self) -> Vec<Feedback> {
        let mut v: Vec<Feedback> = self
            .sessions
            .iter()
            .filter_map(|(p, c)| {
                let l = self.conns.get(c).filter(|c| c.version >= VERSION_LANE)?.sent.lock().unwrap();
                let waiting = l.q.front().map(|x| x.2.elapsed().as_millis() as u64);
                (l.fb.ms.is_some() || waiting.is_some()).then(|| Feedback { name: self.name_of(p), waiting_ms: waiting, ..l.fb.clone() })
            })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }
}
