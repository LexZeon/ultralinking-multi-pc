//! 共享显示器：同一块物理显示器接在几台电脑上（比如外星人接 Mac 和 True_Dragon，ASUS 接三台）。
//!
//! 「这块显示器此刻在显示哪台」只在这里判断一次，摘屏、接屏、启用、光标路线、面板显示都只读这里的结果。
//! 这里是纯逻辑：输入是各台的读数、用户的指定、本机屏的状态和时间，输出是每块显示器的归属和本机每块屏该怎么办。
//! 不碰系统、不碰网络，所以能按真实摆法写场景测试。
//!
//! 规则（用户 2026-12-17 定）：一块显示器同一时间只归一台电脑，谁最后操作就归谁。
//! 1. 同一块显示器 = 各台电脑上同型号的那一块（每台只有一块这个型号才算）。
//! 2. 操作有三个来源，以最后一次为准：面板改「给谁用」（userSet）；显示器报的（某台稳定读出在显示自己 readsHere，
//!    或别的几份都读出不在显示自己、只剩一份 readsAway）；本机系统里它自己出现并稳定了（appeared，不是本软件接回 / 启用的）。
//! 3. 本机认出的操作写进排列（Plan::claim），同步给别的电脑。一次都没见过就照排列；都没有就不知道，不动系统。
//! 4. 本机：归本机就用，归别人就摘（刚出现的、本机正读出在显示本机的先等等），不知道就维持现状。
//! 5. 不是共享屏的屏：完全照用户的标记。

use crate::geometry::{same_monitor, Display};
use crate::monitor::Report;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// 别的电脑读出「在显示我」要连着报这么久才算
pub const STEADY: Duration = Duration::from_secs(3);
/// 读出「不在显示我」要连着报这么久才算（切走比切来可靠：只读出别的输入就够，按键切换后 1–2 秒内跟上）
pub const AWAY_STEADY: Duration = Duration::from_secs(1);
/// 面板刚改了「给谁用」：本软件正在把显示器切过去（接回、切输入、重新协商），这段时间里跟它相反的读数是显示器还没跟上，不算一次操作；过了还这么读才算。
/// 要比闲时读显示器的间隔（10 秒）长出一截，保证切完以后至少又读过一次
pub const SETTLE: Duration = Duration::from_secs(20);
/// 本机系统里自己出现的共享屏要连着在这么久才算一次操作（12-17 真机：显示器扫输入时会 1.5 秒内出现又没了）
pub const APPEAR_STEADY: Duration = Duration::from_secs(2);
/// 标给别人、却刚出现在本机的屏：先等这么久的读数再决定摘不摘（免得摘掉一块正在看的屏）
pub const FRESH_WAIT: Duration = Duration::from_secs(3);
/// 屏断开不到这么久又接上 = 抖了一下（显示器换输入、开菜单、待机时线路会断一下），不是有人在系统里启用它
/// 面板把屏给了另一台、那台自己也开着这块屏：先等它把显示器切过去（读出在显示它），本机再停用，最多等这么久。
/// 先停用的话显示器那一路突然没信号，会黑一下、自己找别的输入，新主人这时读写不了显示器，又要等它稳住才切得过去（12-18 外星人还给 Mac 黑了好几下）
pub const HANDOVER: Duration = Duration::from_secs(5);
pub const BLIP: Duration = Duration::from_secs(5);
/// 一块共享屏这么久没再见到，才忘掉「最后一次是谁操作的」（短暂看不到时照样记着）
pub const FORGET: Duration = Duration::from_secs(24 * 3600);

/// 一台电脑：在不在线、有哪些屏（本机的含已经摘掉的）
pub struct Dev<'a> {
    pub id: &'a str,
    pub online: bool,
    pub displays: &'a [Display],
}

pub struct Input<'a> {
    pub me: &'a str,
    /// 所有电脑（含本机、含不在线的）
    pub devs: Vec<Dev<'a>>,
    /// 各台读到的：哪些屏在显示自己、哪些在显示别人
    pub reports: &'a HashMap<String, Report>,
    /// 排列里标成「给别的电脑用」的屏（"电脑/屏"）
    pub user_away: &'a HashSet<String>,
    /// 排列里的指定（型号键 → 电脑）：标走的屏只剩一份时就是那份；分不出时（那台只有这一块屏、没标走）看这里
    pub pinned: &'a HashMap<String, String>,
    /// 本机系统现在启用着的屏
    pub active: &'a HashSet<String>,
    /// 本机已经摘掉的屏
    pub parked: &'a HashSet<String>,
    /// 本机接着但没启用的显示器（型号名）
    pub idle: &'a [String],
    /// 本机以前当过共享屏、现在系统里没有的显示器（型号名）：显示器切到别的输入时有的接口（DP）连这块屏都看不到，
    /// 线还接着。也算本机的一份（屏 id "idle:型号"），但不去启用它（启用只针对系统报的「接着没启用」）
    pub seen: &'a [String],
    /// 别的电脑接着但没启用、或以前接过的显示器（它们发来的 Msg::Idle）：同一块显示器也接在那台上，算它的一份（屏 id "idle:型号"）
    pub peer_idle: &'a HashMap<String, Vec<String>>,
    /// 别的电脑报的「切到我用哪个编码」（Msg::MyInputs，电脑 → 型号键 → 编码）：报了就是它自己读写得了这块显示器、能自己切过去
    pub peer_inputs: &'a HashMap<String, HashMap<String, u16>>,
    /// 本机能摘屏、协同开着
    pub can_act: bool,
    /// 本机系统里屏自己出现算一次操作（Platform::appear_is_operation）
    pub appear_ops: bool,
    /// 协同开着（认出的操作才写进排列、同步给别的电脑）
    pub collab: bool,
    pub now: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    Unknown,
    /// 那台亲自稳定地读出在显示它
    Sure(String),
    /// 其他各份都读出不在显示自己，只剩这一份
    Likely(String),
}

impl Owner {
    pub fn dev(&self) -> Option<&str> {
        match self {
            Owner::Sure(d) | Owner::Likely(d) => Some(d),
            Owner::Unknown => None,
        }
    }
}

/// 一块共享显示器
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// 型号名（取一份的名字）
    pub name: String,
    /// 每台电脑上的那一份：(电脑, 屏 id)
    pub copies: Vec<(String, String)>,
    pub owner: Owner,
    /// 为什么这么判（诊断、日志）
    pub why: &'static str,
}

/// 本机一块屏该怎么办
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    Use,
    Park,
    /// 不知道，维持现状
    Leave,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub monitors: Vec<Monitor>,
    /// 本机该摘着的屏（完整的一组：不在里面的、摘着的要接回来）
    pub park: HashSet<String>,
    /// 其中自动摘的（不是用户标的：摘和接都不去切显示器输入）
    pub auto: HashSet<String>,
    /// 该启用的接着没启用的显示器（型号名）
    pub wake: Vec<String>,
    /// 用户刚改了标记（照办，不受防来回摘接限制）
    pub user: bool,
    /// 到这个时刻再算一次（等读数稳定、等刚出现的屏读数）
    pub recheck: Option<Instant>,
    /// 本机每块共享屏的决定和原因（诊断）
    pub mine: Vec<(String, Want, &'static str)>,
    /// 本机认出的操作（显示器报在显示某台 / 本机系统里它自己出现了）：（型号名, 给哪台）。写进排列（唯一的归属记录）「仅那台」
    pub claim: Vec<(String, String)>,
}

impl Plan {
    /// dev 上的 id 这一份是不是确知 / 推断不在显示它（光标不进去）
    pub fn away(&self, dev: &str, id: &str) -> bool {
        self.monitor_of(dev, id).is_some_and(|m| m.owner.dev().is_some_and(|o| o != dev))
    }

    /// dev 上的 id 这一份是不是确知 / 推断在显示它（叠着几份时光标交给它）
    pub fn shows(&self, dev: &str, id: &str) -> bool {
        self.monitor_of(dev, id).is_some_and(|m| m.owner.dev() == Some(dev))
    }

    pub fn monitor_of(&self, dev: &str, id: &str) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.copies.iter().any(|(d, i)| d == dev && i == id))
    }
}

/// 跨几次计算要记住的：归属、读数从什么时候起、用户什么时候改的标记
#[derive(Default)]
pub struct Tracker {
    owners: HashMap<String, Owner>,
    /// "电脑/屏" → 从什么时候起一直报「在显示我」
    here_since: HashMap<String, Instant>,
    /// "电脑/屏" → 从什么时候起一直报「不在显示我」
    away_since: HashMap<String, Instant>,
    /// 本机屏第一次出现（启用着）的时刻
    seen: HashMap<String, Instant>,
    user_prev: Option<HashSet<String>>,
    pinned_prev: Option<HashMap<String, String>>,
    /// 已经为它启用过的显示器（同一次归属只启用一次）
    woken: HashSet<String>,
    /// 型号键 → 最后一次操作（时刻、给了哪台、哪来的：userSet 面板 / readsHere 显示器报的 / appeared 系统里出现的）。谁后是谁的
    last: HashMap<String, (Instant, String, &'static str)>,
    /// 本机系统上次启用着的屏（None = 还没看过）
    active_prev: Option<HashSet<String>>,
    /// 本机上次摘着的屏（这次出现了 = 本软件接回的）
    parked_prev: HashSet<String>,
    /// 本机启用某型号的时刻（随后出现的是本软件启用的）
    woke_at: HashMap<String, Instant>,
    /// 本机系统里刚自己出现、还在等稳定的屏 → 出现的时刻
    appearing: HashMap<String, Instant>,
    /// 型号键 → 本机系统里它自己出现并稳定下来的时刻（下一步算成一次操作）
    appeared: HashMap<String, Instant>,
    /// 型号键 → 用户这次改选择之前归哪台（切过去的途中显示器还会照它读）
    before: HashMap<String, String>,
    /// 本机屏上次从系统里消失的时刻（很快又出现 = 抖了一下）
    gone_at: HashMap<String, Instant>,
    /// 型号键 → 最近一次还看得到这块共享屏的时刻
    alive: HashMap<String, Instant>,
    /// "电脑/屏" → 上一次确定的读数（true = 在显示我）。本机摘掉的屏清掉（读不到了，之后的第一次读数不算变化）
    read_was: HashMap<String, bool>,
    /// 这次的「在显示我」/「不在显示我」是从相反读数变过来的（"h:电脑/屏"、"a:电脑/屏"）：只有变化才是操作
    flipped: HashSet<String>,
}

fn key(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

/// 把各台电脑上同一块显示器的几份归到一起（至少两台都有才算共享屏）
pub fn group(devs: &[Dev], idle: &[String], seen: &[String], peer_idle: &HashMap<String, Vec<String>>, me: &str) -> Vec<Monitor> {
    let mut out: Vec<Monitor> = Vec::new();
    for d in devs {
        let mut mine: Vec<(String, String)> = d.displays.iter().map(|s| (s.id.clone(), s.name.clone())).collect();
        // 接着没启用 / 以前接过的那块也是这台的一份（屏 id 用 "idle:型号"）：本机自己知道的，别的电脑告诉我的
        let extra: Vec<&String> = if d.id == me { idle.iter().chain(seen.iter()).collect() } else { peer_idle.get(d.id).map(|v| v.iter().collect()).unwrap_or_default() };
        for n in extra {
            if !d.displays.iter().any(|s| same_monitor(&s.name, n)) && !mine.iter().any(|(_, m)| same_monitor(m, n)) {
                mine.push((format!("idle:{n}"), n.clone()));
            }
        }
        for (id, name) in &mine {
            // 同一台上有两块这个型号：分不清哪块是哪块，不当共享屏
            if mine.iter().filter(|(_, n)| same_monitor(n, name)).count() != 1 {
                continue;
            }
            match out.iter_mut().find(|m| same_monitor(&m.name, name)) {
                Some(m) => {
                    if !m.copies.iter().any(|(dv, _)| dv == d.id) {
                        m.copies.push((d.id.to_string(), id.clone()));
                    }
                }
                None => out.push(Monitor { name: name.clone(), copies: vec![(d.id.to_string(), id.clone())], owner: Owner::Unknown, why: "" }),
            }
        }
    }
    out.retain(|m| m.copies.len() >= 2);
    for m in out.iter_mut() {
        m.copies.sort();
    }
    out.sort_by(|a, b| a.copies.cmp(&b.copies));
    out
}

impl Tracker {
    /// 本机系统里共享屏自己出现（不是本软件接回 / 启用的）：稳定 APPEAR_STEADY 就记成一次操作（型号键 → 稳定的时刻）
    fn watch_appear(&mut self, inp: &Input, monitors: &[Monitor], plan: &mut Plan) {
        let now = inp.now;
        let Some(prev) = self.active_prev.replace(inp.active.clone()) else { return };
        let mine = |id: &str| monitors.iter().find(|m| m.copies.iter().any(|(d, i)| d == inp.me && i == id)).map(|m| key(&m.name));
        // 系统自己断开的（不是本软件摘的）才算可能的抖动
        for id in prev.difference(inp.active).filter(|i| !inp.parked.contains(*i)) {
            self.gone_at.insert(id.clone(), now);
        }
        self.gone_at.retain(|_, t| now.duration_since(*t) < BLIP * 4);
        // 本软件不能摘屏的电脑（Mac）：屏在系统里出现 / 消失只是线路通断（显示器换输入、开菜单、待机都会），不是有人在系统里启用它
        if !inp.can_act || !inp.appear_ops {
            self.appearing.clear();
            self.parked_prev = inp.parked.clone();
            return;
        }
        // 本软件接回（上次摘着、这次不摘了）或启用的，不算
        for id in inp.active.difference(&prev) {
            let Some(k) = mine(id) else { continue };
            // 本软件接回的：上次摘着、这次已经不在摘着的单子里。还在单子里却出现了 = 系统自己（或用户）启用的
            let ours = (self.parked_prev.contains(id) && !inp.parked.contains(id)) || self.woke_at.get(&k).is_some_and(|t| now.duration_since(*t) < Duration::from_secs(10));
            // 刚断开一下又接上：抖动，不是操作
            let blip = self.gone_at.get(id).is_some_and(|t| now.duration_since(*t) < BLIP);
            if !ours && !blip {
                self.appearing.insert(id.clone(), now);
            }
        }
        self.parked_prev = inp.parked.clone();
        // 又没了（一闪而过）或被摘了：不算
        self.appearing.retain(|id, _| inp.active.contains(id));
        let mut done = Vec::new();
        for (id, t) in &self.appearing {
            if now.duration_since(*t) >= APPEAR_STEADY {
                if let Some(k) = mine(id) {
                    self.appeared.insert(k, *t + APPEAR_STEADY);
                }
                done.push(id.clone());
            } else if plan.recheck.is_none_or(|r| *t + APPEAR_STEADY < r) {
                plan.recheck = Some(*t + APPEAR_STEADY);
            }
        }
        for id in done {
            self.appearing.remove(&id);
        }
    }

    /// 面板刚把这块屏给了 owner、本机这份还开着、owner 那份也开着而且还没读出在显示它：等到什么时候（见 HANDOVER）
    fn handing_over(&self, inp: &Input, m: &Monitor, owner: &str, id: &str) -> Option<Instant> {
        // 新主人自己切得过去（它报过切到它用哪个编码）才等；切不了的（读写不了这块显示器）要本机替它切，不等
        if m.why != "userSet" || !inp.active.contains(id) || inp.parked.contains(id) || !inp.peer_inputs.get(owner).is_some_and(|p| p.contains_key(&key(&m.name))) {
            return None;
        }
        let (at, _, _) = self.last.get(&key(&m.name)).filter(|(_, d, w)| d == owner && *w == "userSet")?;
        let dev = inp.devs.iter().find(|d| d.id == owner && d.online)?;
        let (_, copy) = m.copies.iter().find(|(d, i)| d == owner && dev.displays.iter().any(|s| &s.id == i))?;
        if inp.reports.get(owner).is_some_and(|r| r.here.contains(copy)) {
            return None;
        }
        Some(*at + HANDOVER)
    }

    /// 这次没能启用（防来回摘接停着）：下次还要启用
    pub fn unwake(&mut self, names: &[String]) {
        self.woken.retain(|k| !names.iter().any(|n| key(n) == *k));
    }

    pub fn step(&mut self, inp: &Input) -> Plan {
        let now = inp.now;
        let mut plan = Plan::default();
        let recheck = |t: Instant, plan: &mut Plan| {
            if plan.recheck.is_none_or(|r| t < r) {
                plan.recheck = Some(t);
            }
        };

        // 读数从什么时候起一直是「在显示我」
        // 本机摘掉的屏读不到了：摘之前留下的读数作废
        let reported = |dev: &str, id: &str, here: bool| !(dev == inp.me && inp.parked.contains(id)) && inp.reports.get(dev).is_some_and(|r| if here { r.here.contains(id) } else { r.away.contains(id) });
        self.here_since.retain(|k, _| k.split_once('/').is_some_and(|(d, i)| reported(d, i, true)));
        self.away_since.retain(|k, _| k.split_once('/').is_some_and(|(d, i)| reported(d, i, false)));
        for id in inp.parked {
            self.read_was.remove(&format!("{}/{id}", inp.me));
        }
        // 读数只有「从相反的变过来」才是一次操作：屏刚能读（刚出现、刚接回、刚开机）的第一次读数只是现状
        let (here_since, away_since) = (&self.here_since, &self.away_since);
        self.flipped.retain(|f| match f.split_at(2) {
            ("h:", k) => here_since.contains_key(k),
            ("a:", k) => away_since.contains_key(k),
            _ => false,
        });
        for (dev, r) in inp.reports {
            for (here, ids) in [(true, &r.here), (false, &r.away)] {
                for id in ids.iter().filter(|i| reported(dev, i, here)) {
                    let k = format!("{dev}/{id}");
                    let since = if here { &mut self.here_since } else { &mut self.away_since };
                    if !since.contains_key(&k) {
                        since.insert(k.clone(), now);
                        if self.read_was.get(&k) == Some(&!here) {
                            self.flipped.insert(format!("{}{k}", if here { "h:" } else { "a:" }));
                        }
                    }
                    self.read_was.insert(k, here);
                }
            }
        }

        // 用户改了哪些标记
        let mine_away: HashSet<String> = inp.user_away.iter().filter_map(|k| k.strip_prefix(&format!("{}/", inp.me)).map(str::to_string)).collect();
        let changed: HashSet<String> = match &self.user_prev {
            Some(prev) => prev.symmetric_difference(inp.user_away).cloned().collect(),
            None => HashSet::new(),
        };
        plan.user = changed.iter().any(|k| k.starts_with(&format!("{}/", inp.me)));
        self.user_prev = Some(inp.user_away.clone());
        let pinned_of = |p: &HashMap<String, String>, name: &str| p.iter().find(|(k, _)| same_monitor(k, name)).map(|(_, d)| d.clone());
        let pinned_prev = self.pinned_prev.replace(inp.pinned.clone());

        self.seen.retain(|id, _| inp.active.contains(id));
        for id in inp.active {
            self.seen.entry(id.clone()).or_insert(now);
        }

        let mut monitors = group(&inp.devs, inp.idle, inp.seen, inp.peer_idle, inp.me);
        self.watch_appear(inp, &monitors, &mut plan);
        for m in monitors.iter_mut() {
            let k = key(&m.name);
            let prev = self.owners.get(&k).cloned().unwrap_or(Owner::Unknown);
            // 用户在面板（或别的电脑认出操作后）改的「给谁用」：没标走的只剩一份 → 归那份
            let left: Vec<&(String, String)> = m.copies.iter().filter(|(d, i)| !inp.user_away.contains(&format!("{d}/{i}"))).collect();
            let pinned_dev = pinned_of(inp.pinned, &m.name).filter(|d| m.copies.iter().any(|(cd, ci)| cd == d && !inp.user_away.contains(&format!("{cd}/{ci}"))));
            let pin = match left.as_slice() {
                [(d, _)] => Some(d.clone()),
                _ => pinned_dev,
            };
            let pin_changed = pinned_prev.as_ref().is_some_and(|p| pinned_of(p, &m.name) != pinned_of(inp.pinned, &m.name));
            if pin_changed && pin.as_deref() == Some(inp.me) {
                plan.user = true;
            }
            if pin_changed || m.copies.iter().any(|(d, i)| changed.contains(&format!("{d}/{i}"))) {
                match &pin {
                    Some(d) => {
                        // 记录改成了刚认出的那次操作（本机或别的电脑写进去的）：原因照旧，时刻从记录改的这一刻算
                        let why = match self.last.get(&k) {
                            Some((at, ld, w)) if ld == d && now.duration_since(*at) < Duration::from_secs(30) => *w,
                            _ => "userSet",
                        };
                        self.last.insert(k.clone(), (now, d.clone(), why))
                    }
                    None => self.last.remove(&k),
                };
                match prev.dev() {
                    Some(d) => self.before.insert(k.clone(), d.to_string()),
                    None => self.before.remove(&k),
                };
            }
            // 读数还照着改选择之前的那台（显示器还没跟上本软件的切换）：等切完（SETTLE）还这么读才算。
            // 读数在选择之前就这样了的，本来就不算（下面 at > lt 挡掉）；指向第三台的读数是新的操作，不用等
            let was = self.before.get(&k).cloned();
            let settled = |at: Instant, dev: &str, last: &HashMap<String, (Instant, String, &'static str)>| match last.get(&k) {
                Some((lt, ld, "userSet")) if ld != dev && at > *lt && was.as_deref() == Some(dev) => at.max(*lt + SETTLE),
                _ => at,
            };
            // 显示器自己报的：某台连着读出「在显示我」够 STEADY，就是一次「切到它」的操作（时刻 = 稳定下来那一刻）
            for (dev, id) in &m.copies {
                let rk = format!("{dev}/{id}");
                if let Some(t) = self.here_since.get(&rk) {
                    let at = settled(*t + STEADY, dev, &self.last);
                    let counts = self.flipped.contains(&format!("h:{rk}")) || !self.last.contains_key(&k);
                    if !counts {
                    } else if now < at {
                        recheck(at, &mut plan);
                    } else if self.last.get(&k).is_none_or(|(lt, _, _)| at > *lt) {
                        self.last.insert(k.clone(), (at, dev.clone(), "readsHere"));
                        if pin.as_deref() != Some(dev.as_str()) {
                            plan.claim.push((m.name.clone(), dev.clone()));
                        }
                    }
                }
            }
            // 显示器报「切走了」：几份里别的都稳定读出不在显示自己、只剩一份 → 切到了那一份（两台共用时就是另一台）
            let mut away_at: Option<Instant> = None;
            let mut not_away: Vec<&String> = Vec::new();
            let mut away_flipped = !self.last.contains_key(&k);
            for (dev, id) in &m.copies {
                let rk = format!("{dev}/{id}");
                if self.away_since.contains_key(&rk) && self.flipped.contains(&format!("a:{rk}")) {
                    away_flipped = true;
                }
                match self.away_since.get(&rk) {
                    Some(t) if now >= *t + AWAY_STEADY => away_at = away_at.max(Some(*t + AWAY_STEADY)),
                    Some(t) => {
                        recheck(*t + AWAY_STEADY, &mut plan);
                        not_away.push(dev);
                    }
                    None => not_away.push(dev),
                }
            }
            if let (Some(at), [dev], true) = (away_at, not_away.as_slice(), away_flipped) {
                let at = settled(at, dev, &self.last);
                if now < at {
                    recheck(at, &mut plan);
                } else if self.last.get(&k).is_none_or(|(lt, _, _)| at > *lt) {
                    self.last.insert(k.clone(), (at, dev.to_string(), "readsAway"));
                    if pin.as_deref() != Some(dev.as_str()) {
                        plan.claim.push((m.name.clone(), dev.to_string()));
                    }
                }
            }
            // 系统的：本机系统里这块屏自己出现、稳定了（不是本软件接回 / 启用的）= 显示器切到了本机，或用户在系统设置里启用了它
            if let Some(at0) = self.appeared.remove(&k) {
                // 面板刚把它给了别人、本机这份却出现了：多半是显示器在切换中（新主人那一路还没信号，显示器自己找回了本机这一路），
                // 不是有人操作。和读数一样等本软件切完（SETTLE）：到时候还开着才算；被摘了就作罢（12-18 True_Dragon：
                // 用户 05:48:50 在面板给 Mac，4 秒后外星人又在 TD 出现，被当成操作抢回 TD，闪黑 → TD → 再闪黑）
                let at = settled(at0, inp.me, &self.last);
                let still_on = m.copies.iter().any(|(d, i)| d == inp.me && inp.active.contains(i));
                if now < at {
                    if still_on {
                        self.appeared.insert(k.clone(), at0);
                        recheck(at, &mut plan);
                    }
                } else if self.last.get(&k).is_none_or(|(lt, _, _)| at > *lt) {
                    self.last.insert(k.clone(), (at, inp.me.to_string(), "appeared"));
                    if pin.as_deref() != Some(inp.me) {
                        plan.claim.push((m.name.clone(), inp.me.to_string()));
                    }
                }
            }
            // 归属只认一份记录：排列里的指定（带版本号，三台同步，谁后写听谁）。本机认出的操作只能去改这份记录（claim），
            // 记录改了大家一起换；各台不再各算各的（12-17：Mac Studio 和 LexZeon 各算出相反的归属，鼠标来回弹）
            let (owner, why) = match pin {
                Some(d) => {
                    let why = match self.last.get(&k) {
                        Some((_, ld, w)) if *ld == d => *w,
                        _ => "pinned",
                    };
                    (Owner::Sure(d), why)
                }
                None => (Owner::Unknown, "unknown"),
            };
            self.owners.insert(k.clone(), owner.clone());
            if owner.dev() != prev.dev() {
                self.woken.remove(&k);
            }
            m.owner = owner;
            m.why = why;
        }
        // 共享屏一时看不到（换输入时某台上的那份断开一下）照样记着最后一次操作，很久不见才忘
        for m in &monitors {
            self.alive.insert(key(&m.name), now);
        }
        self.alive.retain(|_, t| now.duration_since(*t) < FORGET);
        let alive = self.alive.clone();
        self.owners.retain(|k, _| alive.contains_key(k));
        self.last.retain(|k, _| alive.contains_key(k));
        self.before.retain(|k, _| alive.contains_key(k));
        plan.claim.dedup();
        if !inp.collab {
            plan.claim.clear();
        }

        // 本机每块屏怎么办
        let my_ids: Vec<String> = inp.devs.iter().filter(|d| d.id == inp.me).flat_map(|d| d.displays.iter().map(|s| s.id.clone())).collect();
        for id in &my_ids {
            let user_says_away = mine_away.contains(id);
            let Some(m) = monitors.iter().find(|m| m.copies.iter().any(|(d, i)| d == inp.me && i == id)) else {
                // 不是共享屏：照用户的标记
                if user_says_away {
                    plan.park.insert(id.clone());
                }
                continue;
            };
            let (want, why) = if !inp.can_act {
                (Want::Leave, "cannotAct")
            } else {
                match &m.owner {
                    Owner::Sure(o) | Owner::Likely(o) if o == inp.me => (Want::Use, "mine"),
                    // 本机正读出在显示本机（还没稳定）：先别摘，摘了就读不到了
                    Owner::Sure(_) | Owner::Likely(_) if self.here_since.get(&format!("{}/{id}", inp.me)).is_some_and(|t| now < *t + STEADY) => (Want::Leave, "iReadHere"),
                    Owner::Sure(o) if self.handing_over(inp, m, o, id).is_some_and(|until| now < until) => {
                        recheck(self.handing_over(inp, m, o, id).unwrap(), &mut plan);
                        (Want::Leave, "handover")
                    }
                    Owner::Sure(_) | Owner::Likely(_) => {
                        // 刚出现的先别摘：可能正是用户切到本机（等它稳定下来算一次操作）
                        let fresh = (self.appearing.contains_key(id) || !inp.parked.contains(id)) && self.seen.get(id).is_some_and(|t| now.duration_since(*t) < FRESH_WAIT);
                        if fresh {
                            recheck(self.seen[id] + FRESH_WAIT, &mut plan);
                            (Want::Leave, "freshWait")
                        } else {
                            (Want::Park, "other")
                        }
                    }
                    Owner::Unknown => (Want::Leave, "unknown"),
                }
            };
            let park = match want {
                Want::Park => true,
                Want::Use => false,
                // 不知道：没能力动的照用户标记，能动的维持现状
                Want::Leave => {
                    if inp.can_act {
                        // 不动系统：摘着的照样摘着；系统里又出现了（自己启用的）就别又摘回去
                        inp.parked.contains(id) && !inp.active.contains(id)
                    } else {
                        user_says_away
                    }
                }
            };
            if park {
                plan.park.insert(id.clone());
                // 显示器自己 / 系统里的操作让它归了别人（显示器已经切走了）：摘的时候不去切显示器输入
                let by_monitor = matches!(m.why, "readsHere" | "readsAway" | "appeared");
                // 用户在面板里给了别人（在哪台电脑上点的都算）：要把显示器切过去。本机这份没标走也一样
                // （12-17：外星人是 Mac 唯一一块屏，排列里不标走它，结果被当成自动的，谁都没去切输入）
                let by_user = matches!(m.why, "userSet" | "pinned");
                if by_monitor || (!user_says_away && !by_user) {
                    plan.auto.insert(id.clone());
                }
            }
            plan.mine.push((id.clone(), want, why));
        }

        // 接着没启用的那份：确知 / 推断在显示本机就启用（同一次归属只启用一次）
        if inp.can_act {
            for m in &monitors {
                let Some((_, id)) = m.copies.iter().find(|(d, i)| d == inp.me && i.starts_with("idle:")) else { continue };
                // 只启用系统报的「接着没启用」；以前接过、现在看不到的启用不了
                if !inp.idle.iter().any(|n| same_monitor(n, &m.name)) {
                    continue;
                }
                if m.owner.dev() == Some(inp.me) {
                    let k = key(&m.name);
                    // 启用过一次没成（显示器当时还在别的电脑那一路，这一路没信号）；之后别的电脑读出它切走了 = 显示器切过来了，再启用一次
                    let woke = self.woke_at.get(&k).copied();
                    let switched_since = m.copies.iter().any(|(d, i)| d != inp.me && self.away_since.get(&format!("{d}/{i}")).is_some_and(|t| woke.is_none_or(|w| *t > w)));
                    if self.woken.insert(k.clone()) || switched_since {
                        self.woke_at.insert(k, now);
                        plan.wake.push(id["idle:".len()..].to_string());
                    }
                }
            }
        }
        plan.monitors = monitors;
        plan
    }
}

#[cfg(test)]
mod tests {
    //! 场景按用户的真实摆法：True_Dragon 笔记本 | Mac（外星人 + ASUS）| LexZeon。
    //! 外星人 AW2726DL 接 Mac（DP）和 TD（HDMI）；ASUS PA279 接 Mac（HDMI）、TD（DP）、LexZeon（HDMI）。
    use super::*;

    fn d(id: &str, name: &str) -> Display {
        Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x: 0, y: 0, physical_mm: [600, 340], scale: 1.0 }
    }

    /// 三台电脑各有自己的 Tracker 和摘着的屏；排列（away，唯一的归属记录）大家共用：
    /// 哪台认出操作写进排列（claim），别的电脑马上看到（同一时刻再算一遍）
    struct World {
        mac: Vec<Display>,
        td: Vec<Display>,
        lex: Vec<Display>,
        online: HashSet<&'static str>,
        reports: HashMap<String, Report>,
        away: HashSet<String>,
        pinned: HashMap<String, String>,
        parked: HashMap<&'static str, HashSet<String>>,
        /// TD 上接着没启用的屏（型号名）
        idle: Vec<String>,
        t0: Instant,
        trs: HashMap<&'static str, Tracker>,
        /// 本软件不能摘屏的电脑
        cannot: HashSet<&'static str>,
        /// 不检查「三台归属一致」（只给专门测旧行为的用）
        no_check: bool,
        /// 能摘屏、但系统里屏自己出现不算操作的电脑（Mac：转接头接法）
        no_appear: HashSet<&'static str>,
        /// 各台报的切到它用的编码（Msg::MyInputs）
        peer_inputs: HashMap<String, HashMap<String, u16>>,
    }

    const DEVS: [&str; 3] = ["mac", "td", "lex"];

    impl Plan {
        fn claimed(&self) -> Vec<String> {
            self.claim.iter().map(|(n, _)| n.clone()).collect()
        }
    }

    impl World {
        fn new() -> World {
            World {
                mac: vec![d("1", "Built-in Retina"), d("4", "AW2726DL"), d("5", "ASUS PA279")],
                td: vec![d("DISPLAY1", "Display 1"), d("DISPLAY6", "AW2726DL"), d("DISPLAY5", "ASUS PA279")],
                lex: vec![d("DISPLAY1", "Display 1"), d("DISPLAY2", "ASUS PA279")],
                online: HashSet::from(["mac", "td", "lex"]),
                reports: HashMap::new(),
                away: HashSet::new(),
                pinned: HashMap::new(),
                parked: HashMap::new(),
                idle: vec![],
                t0: Instant::now(),
                trs: HashMap::new(),
                cannot: HashSet::new(),
                no_check: false,
                no_appear: HashSet::new(),
                peer_inputs: HashMap::new(),
            }
        }

        fn say(&mut self, dev: &str, here: &[&str], away: &[&str]) {
            self.reports.insert(dev.into(), Report { here: here.iter().map(|s| s.to_string()).collect(), away: away.iter().map(|s| s.to_string()).collect() });
        }

        /// 那台电脑的系统里摘掉的屏又启用了（用户在系统里启用 / 显示器切过来系统自己启用）
        fn unpark(&mut self, dev: &'static str) {
            self.parked.entry(dev).or_default().clear();
        }

        fn step(&mut self, me: &'static str, now: Instant) -> Plan {
            let all = [("mac", &self.mac), ("td", &self.td), ("lex", &self.lex)];
            let devs: Vec<Dev> = all.iter().map(|(id, ds)| Dev { id, online: self.online.contains(id), displays: ds.as_slice() }).collect();
            let mine = all.iter().find(|(id, _)| *id == me).unwrap().1;
            let parked = self.parked.get(me).cloned().unwrap_or_default();
            let active: HashSet<String> = mine.iter().map(|s| s.id.clone()).filter(|i| !parked.contains(i)).collect();
            let idle: Vec<String> = if me == "td" { self.idle.clone() } else { vec![] };
            // TD 接着没启用的那块：别的电脑从 TD 发来的 Idle 知道（TD 在线才知道）
            let peer_idle: HashMap<String, Vec<String>> = if me != "td" && self.online.contains("td") { HashMap::from([("td".to_string(), self.idle.clone())]) } else { HashMap::new() };
            let inp = Input {
                me,
                devs,
                reports: &self.reports,
                user_away: &self.away,
                pinned: &self.pinned,
                active: &active,
                parked: &parked,
                idle: &idle,
                seen: &[],
                peer_idle: &peer_idle,
                peer_inputs: &self.peer_inputs,
                can_act: !self.cannot.contains(me),
                appear_ops: !self.cannot.contains(me) && !self.no_appear.contains(me),
                collab: true,
                now,
            };
            let p = self.trs.entry(me).or_default().step(&inp);
            // 不能摘屏的电脑上什么也没摘（计划里的 park 只是照用户标记的说法）
            self.parked.insert(me, if self.cannot.contains(me) { HashSet::new() } else { p.park.clone() });
            p
        }

        /// 认出的操作写进排列（和 Engine::claim_layout 一样：那台那份取消标走，别的标走）
        fn apply(&mut self, p: &Plan) {
            for (name, owner) in &p.claim {
                let Some(m) = p.monitors.iter().find(|m| &m.name == name) else { continue };
                self.pinned.insert(key(name), owner.clone());
                for (d, i) in &m.copies {
                    let tag = format!("{d}/{i}");
                    if d == owner {
                        self.away.remove(&tag);
                    } else {
                        self.away.insert(tag);
                    }
                }
            }
        }

        /// 在 t 秒时三台都算一次（me 先算），认出的操作写进排列后再算到没有新操作；返回 me 的结果（claim = me 这次认出的）。
        /// 每次都检查：每块显示器三台算出的归属一样（同一时刻最多一个拥有者）
        fn at(&mut self, me: &'static str, secs: f32) -> Plan {
            let now = self.t0 + Duration::from_secs_f32(secs);
            let order: Vec<&'static str> = std::iter::once(me).chain(DEVS.into_iter().filter(|d| *d != me)).collect();
            let mut claim: Vec<(String, String)> = Vec::new();
            let mut last: HashMap<&'static str, Plan> = HashMap::new();
            for round in 0..4 {
                let mut any = false;
                for dev in &order {
                    if *dev != me && !self.online.contains(dev) {
                        continue;
                    }
                    let p = self.step(dev, now);
                    if !p.claim.is_empty() {
                        any = true;
                        self.apply(&p);
                        if *dev == me {
                            claim.extend(p.claim.iter().cloned());
                        }
                    }
                    last.insert(dev, p);
                }
                if !any {
                    break;
                }
                assert!(round < 3, "{secs}: 写排列停不下来");
            }
            if !self.no_check {
                let owners = |p: &Plan| p.monitors.iter().map(|m| (m.name.clone(), m.owner.clone())).collect::<Vec<_>>();
                let mine = owners(&last[me]);
                for (dev, p) in &last {
                    assert_eq!(owners(p), mine, "{secs}: {dev} 和 {me} 算出的归属不一样");
                }
            }
            let mut p = last.remove(me).unwrap();
            p.claim = claim;
            p
        }
    }

    fn set(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn groups_each_physical_monitor_once() {
        let w = World::new();
        let devs = vec![Dev { id: "mac", online: true, displays: &w.mac }, Dev { id: "td", online: true, displays: &w.td }, Dev { id: "lex", online: true, displays: &w.lex }];
        let g = group(&devs, &[], &[], &HashMap::new(), "td");
        // 外星人两份、ASUS 三份；内建屏和「Display 1」不算
        assert_eq!(g.len(), 2);
        let asus = g.iter().find(|m| m.name.contains("ASUS")).unwrap();
        assert_eq!(asus.copies.len(), 3);
    }

    /// 别的电脑「接着没启用 / 以前接过」的那份也算一份（通用组合：两台、四台、同型号两块、一台全没启用）
    #[test]
    fn copies_not_in_the_system_still_count_everywhere() {
        let a = vec![d("1", "Dell U2723QE")];
        let b = vec![d("1", "Built-in")];
        let c = vec![d("1", "Dell U2723QE"), d("2", "LG 27UK850")];
        let e = vec![d("1", "LG 27UK850"), d("2", "LG 27UK850")];
        let dev = |id: &'static str, ds: &'static [Display]| Dev { id, online: true, displays: ds };
        let (a, b, c, e): (&'static [Display], &'static [Display], &'static [Display], &'static [Display]) =
            (Box::leak(a.into_boxed_slice()), Box::leak(b.into_boxed_slice()), Box::leak(c.into_boxed_slice()), Box::leak(e.into_boxed_slice()));
        // 两台：b 那份没启用（b 告诉 a），a 和 b 算出来一样
        let devs = vec![dev("a", a), dev("b", b)];
        let peer = HashMap::from([("b".to_string(), vec!["DELL U2723QE".to_string()])]);
        let ga = group(&devs, &[], &[], &peer, "a");
        let gb = group(&devs, &["Dell U2723QE".into()], &[], &HashMap::new(), "b");
        assert_eq!(ga.len(), 1);
        assert_eq!(ga[0].copies, vec![("a".into(), "1".into()), ("b".into(), "idle:DELL U2723QE".into())]);
        assert_eq!(gb[0].copies.len(), 2, "b 自己看到的和 a 看到的同一块屏");
        // b 以前接过（DP：显示器切走后连屏都看不到）：b 自己记得，也告诉了 a
        let gb = group(&devs, &[], &["Dell U2723QE".into()], &HashMap::new(), "b");
        assert_eq!(gb[0].copies.len(), 2);
        // 四台：Dell 接 a、b（没启用）、c；LG 接 c 和 e（e 上两块同型号：分不清，不算）
        let devs = vec![dev("a", a), dev("b", b), dev("c", c), dev("e", e)];
        let g = group(&devs, &[], &[], &peer, "a");
        assert_eq!(g.len(), 1, "{g:?}");
        assert_eq!(g[0].copies.len(), 3);
        // 一台全没启用（b 上什么共享屏都没启用）也照样列出；没人有第二份的不算共享屏
        let devs = vec![dev("a", a), dev("b", b)];
        assert!(group(&devs, &[], &[], &HashMap::new(), "a").is_empty());
        // 系统里已经有了的不会再多出一份 idle
        let devs = vec![dev("a", a), dev("c", c)];
        let peer = HashMap::from([("c".to_string(), vec!["Dell U2723QE".to_string()])]);
        let g = group(&devs, &[], &[], &peer, "a");
        assert_eq!(g[0].copies, vec![("a".into(), "1".into()), ("c".into(), "1".into())]);
    }

    /// 以前接过、现在看不到的那份归本机时不去「启用」（启用只对系统报的接着没启用）
    #[test]
    fn remembered_copy_is_not_woken() {
        let mut w = World::new();
        w.pinned.insert("aw2726dl".into(), "td".into());
        // TD 上外星人只是以前接过，不是「接着没启用」
        let mac = w.mac.clone();
        let td: Vec<Display> = vec![d("DISPLAY1", "Display 1")];
        let devs = vec![Dev { id: "mac", online: true, displays: &mac }, Dev { id: "td", online: true, displays: &td }];
        let active: HashSet<String> = HashSet::from(["DISPLAY1".to_string()]);
        let none = HashSet::new();
        let empty = HashMap::new();
        let mut tr = Tracker::default();
        let inp = Input {
            me: "td",
            devs,
            reports: &w.reports,
            user_away: &none,
            pinned: &w.pinned,
            active: &active,
            parked: &none,
            idle: &[],
            seen: &["AW2726DL".into()],
            peer_idle: &empty,
            peer_inputs: &HashMap::new(),
            can_act: true,
            appear_ops: true,
            collab: true,
            now: Instant::now(),
        };
        let p = tr.step(&inp);
        assert!(p.monitors.iter().any(|m| m.name == "AW2726DL" && m.copies.len() == 2), "以前接过的那份照样算");
        assert!(p.wake.is_empty(), "以前接过、现在看不到的不去启用");
    }

    #[test]
    fn peer_reading_must_be_steady_before_parking() {
        // 12-14：Mac 偶尔读出 ASUS 在显示 Mac，TD 那份被摘掉、再接回，桌面一直收缩
        let mut w = World::new();
        w.say("mac", &["5"], &[]);
        assert!(w.at("td", 0.0).park.is_empty());
        w.say("mac", &[], &[]);
        assert!(w.at("td", 1.0).park.is_empty(), "一闪而过的读数不摘");
        w.say("mac", &["5"], &[]);
        let p = w.at("td", 2.0);
        assert!(p.park.is_empty());
        assert!(p.recheck.is_some(), "等够 3 秒再看");
        assert_eq!(w.at("td", 5.1).park, set(&["DISPLAY5"]), "连着报够 3 秒才摘");
    }

    #[test]
    fn reading_dropout_is_not_switching_away() {
        // 12-14：摘掉后 Mac 下一次读不出，被当成切走了→接回→再摘，来回翻
        let mut w = World::new();
        w.say("mac", &["4"], &[]);
        w.at("td", 0.0);
        assert_eq!(w.at("td", 3.5).park, set(&["DISPLAY6"]));
        assert_eq!(w.at("td", 3.5).auto, set(&["DISPLAY6"]), "自动摘的不切显示器输入");
        for (i, r) in [(&[][..], &[][..]), (&["4"][..], &[][..]), (&[][..], &[][..])].iter().enumerate() {
            w.say("mac", r.0, r.1);
            assert_eq!(w.at("td", 10.0 + i as f32).park, set(&["DISPLAY6"]), "读不出≠切走");
        }
        // Mac 掉线：多半还在显示 Mac，照样摘着
        w.online.remove("mac");
        w.reports.remove("mac");
        assert_eq!(w.at("td", 20.0).park, set(&["DISPLAY6"]));
    }

    #[test]
    fn switched_to_me_is_restored_when_owner_reads_away() {
        // 外星人从 Mac 切到 TD：Mac 读出切走（两台共用：切到的只能是 TD）→ TD 那份（摘着，读不到）接回
        let mut w = World::new();
        w.say("mac", &["4"], &[]);
        w.at("td", 0.0);
        assert_eq!(w.at("td", 3.5).park, set(&["DISPLAY6"]));
        w.say("mac", &[], &["4"]);
        assert_eq!(w.at("td", 5.0).park, set(&["DISPLAY6"]), "切走要稳定 1 秒");
        let p = w.at("td", 6.1);
        assert!(p.park.is_empty());
        let m = p.monitor_of("td", "DISPLAY6").unwrap();
        assert_eq!((m.owner.clone(), m.why), (Owner::Sure("td".into()), "readsAway"));
        assert_eq!(p.claimed(), vec!["AW2726DL".to_string()], "TD 认出操作：写进排列「仅 TD」");
        // 接回来以后 TD 一时读不出：保持
        w.say("mac", &[], &[]);
        assert!(w.at("td", 7.0).park.is_empty());
        // 切回 Mac：Mac 稳定读出在显示 Mac → 再摘
        w.say("mac", &["4"], &[]);
        assert!(w.at("td", 10.0).park.is_empty());
        assert_eq!(w.at("td", 13.1).park, set(&["DISPLAY6"]));
    }

    #[test]
    fn same_interface_without_proof_touches_nothing() {
        // 12-14：Mac 和 LexZeon 都用 HDMI 接 ASUS，读不出到底是谁（verdict 不下结论）→ 谁也不摘
        let mut w = World::new();
        w.say("td", &[], &["DISPLAY5"]);
        for me in ["lex", "mac", "td"] {
            w.unpark("td");
            let p = w.at(me, 10.0);
            assert!(p.park.is_empty(), "{me} 不该摘");
        }
        let p = w.at("lex", 11.0);
        assert_eq!(p.monitor_of("lex", "DISPLAY2").unwrap().owner, Owner::Unknown, "TD 读出不是它，但剩 Mac、LexZeon 两份，不猜");
    }

    #[test]
    fn i_never_park_a_screen_i_read_as_mine() {
        let mut w = World::new();
        w.say("mac", &["4"], &[]);
        w.at("td", 0.0);
        w.at("td", 3.5);
        // 显示器切到 TD：Mac 读出切走，TD 那份接回后读出在显示本机
        w.unpark("td");
        w.say("mac", &[], &["4"]);
        w.say("td", &["DISPLAY6"], &[]);
        assert!(w.at("td", 4.0).park.is_empty(), "本机正读出在显示本机：先别摘");
        let p = w.at("td", 7.1);
        assert!(p.park.is_empty());
        assert_eq!(p.monitor_of("td", "DISPLAY6").unwrap().owner, Owner::Sure("td".into()), "后来的操作算数");
    }

    #[test]
    fn user_pin_is_followed_until_reading_says_otherwise() {
        // 用户把外星人指定给 Mac（TD 那份标走）
        let mut w = World::new();
        w.away.insert("td/DISPLAY6".into());
        let p = w.at("td", 0.0);
        assert!(p.park.is_empty(), "刚出现的先等等");
        assert!(p.recheck.is_some());
        let p = w.at("td", 3.5);
        assert_eq!(p.park, set(&["DISPLAY6"]));
        assert_eq!(p.monitor_of("td", "DISPLAY6").unwrap().why, "pinned");
        // 用户按显示器按钮切回 TD，Windows 自己启用、TD 读出在显示自己：后来的操作，归 TD
        w.unpark("td");
        w.say("td", &["DISPLAY6"], &[]);
        assert!(w.at("td", 30.0).park.is_empty());
        let p = w.at("td", 33.1);
        assert!(p.park.is_empty());
        assert_eq!(p.claimed(), vec!["AW2726DL".to_string()]);
    }

    #[test]
    fn user_change_wins_for_a_while() {
        let mut w = World::new();
        w.say("mac", &["4"], &[]);
        w.at("td", 0.0);
        assert_eq!(w.at("td", 4.0).park, set(&["DISPLAY6"]));
        // 用户把外星人指定给 TD（Mac 那份标走）：马上照办，哪怕 Mac 还读着在显示自己（软件去切显示器输入）
        w.away.insert("mac/4".into());
        w.away.remove("td/DISPLAY6");
        let p = w.at("mac", 5.0);
        assert!(p.user);
        assert_eq!(p.park, set(&["4"]));
        assert_eq!(p.monitor_of("td", "DISPLAY6").unwrap().owner, Owner::Sure("td".into()));
        w.say("td", &["DISPLAY6"], &[]);
        assert_eq!(w.at("mac", 30.0).park, set(&["4"]));
        assert_eq!(w.at("mac", 60.0).park, set(&["4"]), "没有新的操作就一直照用户的");
        // 之后显示器报切走了（TD 读出不在显示 TD）：这是更晚的操作 → 归 Mac
        w.say("td", &[], &["DISPLAY6"]);
        w.at("mac", 61.0);
        let p = w.at("mac", 62.1);
        assert!(p.park.is_empty());
        assert_eq!(p.monitor_of("mac", "4").unwrap().owner, Owner::Sure("mac".into()));
    }

    /// 给出去的是那台电脑唯一一块屏（12-17 Mac Studio 只剩外星人）：排列里不标走它（系统不让停用最后一块），
    /// 但这是用户在面板里给的，照样要把显示器切过去（不能当成显示器自己切走的）
    #[test]
    fn giving_away_the_only_screen_still_switches_the_monitor() {
        let mut w = World::new();
        w.mac = vec![d("4", "AW2726DL")];
        w.td = vec![d("DISPLAY1", "Display 1")];
        w.idle = vec!["AW2726DL".into()];
        w.say("mac", &["4"], &[]);
        w.at("mac", 0.0);
        w.at("mac", 4.0);
        // 用户在 TD 的面板上把外星人给 TD：指定给 TD，Mac 那份不标走（不然 Mac 就没有屏了）
        w.pinned.insert("aw2726dl".into(), "td".into());
        w.away.remove("td/idle:AW2726DL");
        let p = w.at("mac", 5.0);
        assert_eq!(p.monitor_of("mac", "4").unwrap().owner, Owner::Sure("td".into()));
        assert!(p.park.contains("4"));
        assert!(!p.auto.contains("4"), "用户给的：要去切显示器输入");
    }

    /// 用户的规则（12-17）：一块显示器一台电脑，谁后操作是谁的（面板、显示器自己、电脑系统）
    #[test]
    fn last_operation_wins() {
        let mut w = World::new();
        // 面板选「仅 TD」
        w.away = set(&["mac/5", "lex/DISPLAY2"]);
        w.at("lex", 0.0);
        let p = w.at("lex", 1.0);
        assert_eq!(p.monitor_of("lex", "DISPLAY2").unwrap().owner, Owner::Sure("td".into()));
        // 之后按显示器按键切到 Mac，Mac 稳定读出在显示自己 → 归 Mac（Mac 写进排列）
        w.say("mac", &["5"], &[]);
        w.at("mac", 10.0);
        let p = w.at("mac", 13.1);
        assert_eq!(p.monitor_of("mac", "5").unwrap().owner, Owner::Sure("mac".into()));
        assert_eq!(p.claimed(), vec!["ASUS PA279".to_string()]);
        // 再之后面板选「仅 LexZeon」→ 归 LexZeon，哪怕 Mac 还读着在显示自己
        w.away = set(&["mac/5", "td/DISPLAY5"]);
        let p = w.at("mac", 20.0);
        assert_eq!(p.monitor_of("mac", "5").unwrap().owner, Owner::Sure("lex".into()));
        assert!(p.claim.is_empty(), "Mac 一直读着同一个结果，不是新的操作");
        assert_eq!(w.at("mac", 60.0).monitor_of("mac", "5").unwrap().owner, Owner::Sure("lex".into()));
    }

    /// 12-17 build.207 自测：面板从「仅 Mac」改成「仅 LexZeon」，LexZeon 接回后头几秒还读出不在显示自己（显示器还没切过来），
    /// Mac 就当成「切到 Mac 了」抢回去，1 秒后又回 LexZeon。现在：跟面板刚做的选择相反的读数，等本软件切完（SETTLE）还这么读才算
    #[test]
    fn reading_while_switching_is_not_an_operation() {
        let mut w = World::new();
        w.td.retain(|s| s.id != "DISPLAY5");
        w.away = set(&["lex/DISPLAY2"]);
        w.at("mac", 0.0);
        assert_eq!(w.at("mac", 1.0).monitor_of("mac", "5").unwrap().owner, Owner::Sure("mac".into()));
        w.away = set(&["mac/5"]);
        w.at("mac", 10.0);
        // LexZeon 接回，读出还不在显示自己 6.5 秒，然后在显示自己
        w.say("lex", &[], &["DISPLAY2"]);
        for t in [10.7, 11.7, 12.0, 14.0, 17.0] {
            let p = w.at("mac", t);
            assert!(p.claim.is_empty(), "{t}: 还在切");
            assert_eq!(p.monitor_of("mac", "5").unwrap().owner, Owner::Sure("lex".into()), "{t}");
        }
        w.say("lex", &["DISPLAY2"], &[]);
        for t in [17.2, 20.3, 35.0] {
            let p = w.at("mac", t);
            assert!(p.claim.is_empty(), "{t}");
            assert_eq!(p.monitor_of("mac", "5").unwrap().owner, Owner::Sure("lex".into()), "{t}");
        }
        // 之后用户按按键切回 Mac：LexZeon 一直读出不在显示自己 → 照样算 Mac 的
        w.say("lex", &[], &["DISPLAY2"]);
        w.at("mac", 50.0);
        let p = w.at("mac", 51.1);
        assert_eq!(p.monitor_of("mac", "5").unwrap().owner, Owner::Sure("mac".into()));
        assert_eq!(p.claimed(), vec!["ASUS PA279".to_string()]);
    }

    /// 12-17 build.210：选「仅 Mac」后 LexZeon 摘了 ASUS；换输入时 Mac 上那份断开 1.5 秒，共享屏分组跟着没了，
    /// 「最后一次操作」被删，分组回来时 LexZeon 摘之前留下的「在显示我」被当成新操作抢了回去
    #[test]
    fn brief_absence_keeps_last_operation_and_parked_readings_are_void() {
        let mut w = World::new();
        w.td.retain(|s| s.id != "DISPLAY5");
        let asus = w.mac.iter().find(|s| s.id == "5").cloned().unwrap();
        w.say("lex", &["DISPLAY2"], &[]);
        w.at("lex", 0.0);
        assert_eq!(w.at("lex", 3.1).monitor_of("lex", "DISPLAY2").unwrap().owner, Owner::Sure("lex".into()));
        // 面板选「仅 Mac」：LexZeon 摘掉
        w.away = set(&["lex/DISPLAY2"]);
        let p = w.at("lex", 10.0);
        assert_eq!(p.park, set(&["DISPLAY2"]));
        // Mac 上那份断开一下又回来（LexZeon 的读数还是摘之前的「在显示我」）
        w.mac.retain(|s| s.id != "5");
        w.at("lex", 12.0);
        w.mac.push(asus);
        for t in [13.5, 14.0, 17.0, 30.0] {
            let p = w.at("lex", t);
            assert!(p.claim.is_empty(), "{t}: 摘之前的读数不是新操作");
            assert_eq!(p.monitor_of("mac", "5").unwrap().owner, Owner::Sure("mac".into()), "{t}");
            assert_eq!(p.park, set(&["DISPLAY2"]), "{t}");
        }
    }

    /// 12-17 build.210：ASUS 经转接头接 Mac，显示器换输入 / 开菜单 / 待机时 Mac 系统里它断开 1.5 秒又接上，
    /// Mac 把「出现」当成用户切到 Mac，把「仅 LexZeon」改成了「仅 Mac」。不能摘屏的电脑上，出现不算操作
    #[test]
    fn appearing_where_we_cannot_park_is_not_an_operation() {
        let mut w = World::new();
        w.cannot.insert("mac");
        let asus = w.mac.iter().find(|s| s.id == "5").cloned().unwrap();
        w.away = set(&["mac/5", "td/DISPLAY5"]);
        w.at("mac", 0.0);
        w.at("mac", 1.0);
        for i in 0..3 {
            let t = 10.0 + i as f32 * 20.0;
            w.mac.retain(|s| s.id != "5");
            assert!(w.at("mac", t).claim.is_empty());
            w.mac.push(asus.clone());
            for dt in [1.5, 4.0, 8.0] {
                let p = w.at("mac", t + dt);
                assert!(p.claim.is_empty(), "{}: 出现不算操作", t + dt);
                assert_eq!(p.monitor_of("mac", "5").unwrap().owner, Owner::Sure("lex".into()));
            }
        }
        // Mac 读到的显示器读数照样算：读出在显示 Mac → 归 Mac
        w.say("mac", &["5"], &[]);
        w.at("mac", 80.0);
        let p = w.at("mac", 83.1);
        assert_eq!(p.monitor_of("mac", "5").unwrap().owner, Owner::Sure("mac".into()));
        assert_eq!(p.claimed(), vec!["ASUS PA279".to_string()]);
    }

    /// 面板刚选完马上又按了显示器按键切走：切完的时间过了还这么读，就算那次按键
    #[test]
    fn button_right_after_panel_still_counts() {
        let mut w = World::new();
        w.td.retain(|s| s.id != "DISPLAY5");
        w.away = set(&["lex/DISPLAY2"]);
        w.say("lex", &["DISPLAY2"], &[]);
        w.at("mac", 0.0);
        w.away = set(&["mac/5"]);
        w.at("mac", 10.0);
        w.say("lex", &[], &["DISPLAY2"]);
        w.at("mac", 12.0);
        assert!(w.at("mac", 29.9).claim.is_empty());
        let p = w.at("mac", 30.1);
        assert_eq!(p.monitor_of("mac", "5").unwrap().owner, Owner::Sure("mac".into()));
        assert_eq!(p.claimed(), vec!["ASUS PA279".to_string()]);
    }

    /// 12-17 真机：ASUS 选的是 Mac，用户按按键切到 LexZeon（HDMI2）：LexZeon 的 Windows 里 ASUS 出现了，
    /// 软件 1 秒内就照「仅 Mac」把它摘了。现在：自己出现的先不摘，稳定 2 秒算一次操作，归 LexZeon
    #[test]
    fn appearing_in_my_system_is_an_operation() {
        let mut w = World::new();
        let asus = w.lex.iter().find(|s| s.id == "DISPLAY2").cloned().unwrap();
        w.away = set(&["lex/DISPLAY2", "td/DISPLAY5"]);
        w.lex.retain(|s| s.id != "DISPLAY2");
        w.at("lex", 0.0);
        w.at("lex", 5.0);
        // 出现了：先不摘
        w.lex.push(asus.clone());
        let p = w.at("lex", 6.0);
        assert!(p.park.is_empty(), "刚出现的先不摘");
        assert!(p.recheck.is_some());
        let p = w.at("lex", 8.1);
        assert!(p.park.is_empty());
        let m = p.monitor_of("lex", "DISPLAY2").unwrap();
        assert_eq!((m.owner.clone(), m.why), (Owner::Sure("lex".into()), "appeared"));
        assert_eq!(p.claimed(), vec!["ASUS PA279".to_string()]);
    }

    /// 12-18 True_Dragon 真机：用户在面板把外星人给 Mac（Mac 睡着、那一路没信号），4 秒后外星人在 TD 的 Windows 里又出现
    /// （显示器自己找回了 TD 那一路），被当成操作抢回 TD；用户再给 Mac → 摘 → 黑，来回闪。
    /// 现在：面板刚给了别人、本机这份才出现的，等 SETTLE 还开着才算；先照面板摘掉，摘了就作罢
    #[test]
    fn reappearing_right_after_giving_away_is_not_an_operation() {
        let mut w = World::new();
        let aw = w.td.iter().find(|s| s.id == "DISPLAY6").cloned().unwrap();
        w.away = set(&["mac/4"]);
        w.at("td", 0.0);
        // 显示器切走了：TD 系统里成了「接着没启用」
        w.td.retain(|s| s.id != "DISPLAY6");
        w.idle = vec!["AW2726DL".into()];
        w.at("td", 2.0);
        // 面板给 Mac
        w.away = set(&["td/DISPLAY6", "td/idle:AW2726DL"]);
        w.at("td", 10.0);
        // 4 秒后又在 TD 出现
        w.idle.clear();
        w.td.push(aw.clone());
        w.at("td", 14.0);
        let mut parked_it = false;
        for t in [16.1, 18.0, 20.0, 25.0] {
            let p = w.at("td", t);
            assert!(p.claim.is_empty(), "{t} 秒不能算成操作抢回");
            parked_it |= p.park.contains("DISPLAY6");
        }
        assert!(parked_it, "照面板摘掉");
        // 摘了：过了 SETTLE 也不算
        w.td.retain(|s| s.id != "DISPLAY6");
        w.parked.entry("td").or_default().insert("DISPLAY6".into());
        assert!(w.at("td", 26.0).claim.is_empty());
        assert!(w.at("td", 31.0).claim.is_empty());
        assert!(w.at("td", 40.0).claim.is_empty());
    }

    /// 面板把屏还给另一台、那台也开着这块屏：本机先别停用，等那台读出在显示它（或等满 HANDOVER）再停用，
    /// 显示器只黑一次（12-18 外星人还给 Mac：TD 先停用，显示器没信号黑了，Mac 2 秒读不了显示器才切回来）
    #[test]
    fn handing_back_waits_for_the_new_owner_to_switch() {
        let start = |mac_can_switch: bool| {
            let mut w = World::new();
            if mac_can_switch {
                w.peer_inputs.insert("mac".into(), HashMap::from([("aw2726dl".to_string(), 0x0Fu16)]));
            }
            w.away = set(&["mac/4"]);
            w.at("td", 0.0);
            w.at("td", 10.0);
            // 面板还给 Mac
            w.away = set(&["td/DISPLAY6"]);
            w
        };
        let mut w = start(true);
        let p = w.at("td", 11.0);
        assert!(!p.park.contains("DISPLAY6"), "先等 Mac 切过去");
        assert!(p.recheck.is_some());
        // Mac 读出在显示它了：马上停用
        w.say("mac", &["4"], &[]);
        assert!(w.at("td", 12.0).park.contains("DISPLAY6"));
        // Mac 一直没读出：等满 HANDOVER 也停用
        let mut w = start(true);
        w.at("td", 10.1);
        assert!(!w.at("td", 14.9).park.contains("DISPLAY6"));
        assert!(w.at("td", 15.2).park.contains("DISPLAY6"));
        // Mac 自己切不了（没报过编码）：不等，本机马上停用并替它切
        let mut w = start(false);
        assert!(w.at("td", 10.1).park.contains("DISPLAY6"));
    }

    /// 12-17 build.211 真机：LexZeon 在 Windows 里点「扩展」，ASUS 出现；接回后第一次读到的是「17 在显示 Mac」
    /// （显示器还在 Mac 那一路），被当成 Mac 的 readsAway 操作，晚于出现，归回 Mac 又摘掉。
    /// 刚能读的第一次读数只是现状，不是操作：出现的那次操作算数，归 LexZeon
    #[test]
    fn first_reading_after_appearing_is_not_an_operation() {
        let mut w = World::new();
        w.td.retain(|s| s.id != "DISPLAY5");
        let asus = w.lex.iter().find(|s| s.id == "DISPLAY2").cloned().unwrap();
        w.away = set(&["lex/DISPLAY2"]);
        w.lex.retain(|s| s.id != "DISPLAY2");
        w.at("lex", 0.0);
        w.at("lex", 5.0);
        w.lex.push(asus.clone());
        w.at("lex", 6.0);
        w.say("lex", &[], &["DISPLAY2"]);
        w.at("lex", 7.5);
        let p = w.at("lex", 8.1);
        assert_eq!(p.claimed(), vec!["ASUS PA279".to_string()]);
        for t in [8.6, 9.0, 12.0, 20.0] {
            let p = w.at("lex", t);
            assert!(p.park.is_empty(), "{t}: 第一次读数不把它判回 Mac");
            assert_eq!(p.monitor_of("lex", "DISPLAY2").unwrap().owner.dev(), Some("lex"));
        }
        // 之后真的有人按键切回 Mac：LexZeon 读数从「在显示我」变成「不在」，这是操作
        w.say("lex", &["DISPLAY2"], &[]);
        w.at("lex", 21.0);
        w.say("lex", &[], &["DISPLAY2"]);
        w.at("lex", 30.0);
        let p = w.at("lex", 31.1);
        assert_eq!(p.monitor_of("lex", "DISPLAY2").unwrap().owner.dev(), Some("mac"));
    }

    /// 12-17 20:02 真机：面板把 ASUS 给 LexZeon，LexZeon 接回后第一次读到「还在显示 Mac」，自己判给 Mac 又摘掉；
    /// Mac Studio 照排列判给 LexZeon。两台归属相反 9 分钟，鼠标在两台间来回弹。
    /// 现在：归属只认排列这一份记录，三台任何时刻一致（World::at 每次都检查）
    #[test]
    fn panel_choice_is_the_same_on_every_computer() {
        let mut w = World::new();
        w.cannot.insert("mac");
        w.td.retain(|s| s.id != "DISPLAY5");
        w.away = set(&["lex/DISPLAY2"]);
        w.at("lex", 0.0);
        assert_eq!(w.at("lex", 4.0).park, set(&["DISPLAY2"]));
        // 面板选「仅 LexZeon」
        w.away = set(&["mac/5"]);
        let p = w.at("lex", 10.0);
        assert!(p.park.is_empty(), "接回");
        // 接回后显示器还在 Mac 那一路（本软件正去切）：读到不在显示本机
        w.say("lex", &[], &["DISPLAY2"]);
        for t in [10.5, 11.6, 13.0, 20.0, 31.0, 45.0] {
            let p = w.at("lex", t);
            assert!(p.park.is_empty(), "{t}: 不判回 Mac");
            assert_eq!(p.monitor_of("mac", "5").unwrap().owner.dev(), Some("lex"));
            assert_eq!(w.at("mac", t).monitor_of("mac", "5").unwrap().owner.dev(), Some("lex"), "{t}: Mac Studio 也认 LexZeon");
        }
        // 切过来了
        w.say("lex", &["DISPLAY2"], &[]);
        assert!(w.at("lex", 46.0).park.is_empty());
        assert!(w.at("lex", 50.0).claim.is_empty(), "本来就归它，不用再写");
    }

    /// 两台同时认出相反的操作（Mac 读出外星人切回 Mac、TD 系统里它刚出现）：写进排列谁后听谁，三台最后一致
    #[test]
    fn simultaneous_operations_settle_on_one_owner() {
        let mut w = World::new();
        w.say("mac", &[], &["4"]);
        w.say("td", &["DISPLAY6"], &[]);
        w.at("td", 0.0);
        let p = w.at("td", 4.0);
        assert_eq!(p.monitor_of("td", "DISPLAY6").unwrap().owner.dev(), Some("td"));
        // 同一刻：Mac 读出切回自己，TD 读出不在自己
        w.say("mac", &["4"], &[]);
        w.say("td", &[], &["DISPLAY6"]);
        w.at("mac", 10.0);
        let p = w.at("mac", 13.1);
        assert_eq!(p.monitor_of("mac", "4").unwrap().owner.dev(), Some("mac"));
        assert_eq!(w.at("td", 13.2).park, set(&["DISPLAY6"]));
    }

    /// Mac Studio 现在也能摘屏（12-17）：ASUS 归 LexZeon 时 Mac 摘掉自己那份；
    /// 显示器换输入时转接头那份断一下又接上、出现在 Mac 系统里，仍然不算操作（不抢回来）
    #[test]
    fn mac_parks_now_but_its_hotplug_is_still_not_an_operation() {
        let mut w = World::new();
        w.no_appear.insert("mac");
        w.td.retain(|s| s.id != "DISPLAY5");
        w.away = set(&["mac/5"]);
        w.at("mac", 0.0);
        assert_eq!(w.at("mac", 4.0).park, set(&["5"]), "归 LexZeon：Mac 摘掉自己那份");
        // 用户在 Mac 的系统设置里又启用了它 / 转接头线路抖了一下：系统里出现了
        w.unpark("mac");
        for t in [6.0, 8.5, 12.0] {
            let p = w.at("mac", t);
            assert!(p.claim.is_empty(), "{t}: 出现不算操作");
            assert_eq!(p.monitor_of("mac", "5").unwrap().owner.dev(), Some("lex"));
        }
    }

    /// 显示器扫输入时 HDMI 会一闪而过：不算操作
    #[test]
    fn blip_is_not_an_operation() {
        let mut w = World::new();
        let asus = w.lex.iter().find(|s| s.id == "DISPLAY2").cloned().unwrap();
        w.away = set(&["lex/DISPLAY2", "td/DISPLAY5"]);
        w.lex.retain(|s| s.id != "DISPLAY2");
        w.at("lex", 0.0);
        for i in 0..4 {
            let t = 5.0 + i as f32 * 3.0;
            w.lex.push(asus.clone());
            assert!(w.at("lex", t).claim.is_empty());
            w.lex.retain(|s| s.id != "DISPLAY2");
            assert!(w.at("lex", t + 1.5).claim.is_empty());
        }
        assert_eq!(w.at("lex", 30.0).monitor_of("mac", "5").unwrap().owner.dev(), Some("mac"));
    }

    /// 本软件自己接回的屏出现了：不是用户的操作
    #[test]
    fn our_own_restore_is_not_an_operation() {
        let mut w = World::new();
        w.away = set(&["lex/DISPLAY2", "td/DISPLAY5"]);
        w.at("lex", 0.0);
        assert_eq!(w.at("lex", 3.5).park, set(&["DISPLAY2"]));
        // 面板改成「仅 LexZeon」：接回
        w.away = set(&["mac/5", "td/DISPLAY5"]);
        let p = w.at("lex", 10.0);
        assert!(p.park.is_empty());
        w.at("lex", 11.0);
        let p = w.at("lex", 13.0);
        assert!(p.claim.is_empty(), "{:?}", p.claim);
        assert_eq!(p.monitor_of("lex", "DISPLAY2").unwrap().why, "userSet");
    }

    #[test]
    fn idle_copy_is_enabled_once_when_switched_here() {
        // TD「仅电脑屏幕」，外星人接着没启用；切到 TD 后 Mac 读出切走 → TD 启用一次
        let mut w = World::new();
        w.td.retain(|s| s.id != "DISPLAY6");
        w.idle = vec!["AW2726DL".into()];
        w.say("mac", &["4"], &[]);
        assert!(w.at("td", 0.0).wake.is_empty());
        w.say("mac", &[], &["4"]);
        assert!(w.at("td", 1.0).wake.is_empty(), "切走要稳定 1 秒");
        assert_eq!(w.at("td", 2.1).wake, vec!["AW2726DL".to_string()]);
        assert!(w.at("td", 5.0).wake.is_empty(), "同一次只启用一次");
        // ASUS 没人读出切走：不跟着启用
        w.idle.push("ASUS PA279".into());
        assert!(w.at("td", 6.0).wake.is_empty());
    }

    #[test]
    fn mac_cannot_detach_only_routes() {
        let mut w = World::new();
        w.cannot.insert("mac");
        w.say("td", &["DISPLAY6"], &[]);
        w.at("mac", 0.0);
        let p = w.at("mac", 4.0);
        assert!(p.mine.iter().all(|(_, w, why)| *w == Want::Leave && *why == "cannotAct"), "Mac 摘不了屏，什么都不动");
        assert!(p.away("mac", "4"), "光标不进 Mac 那份");
        assert!(p.shows("td", "DISPLAY6"), "叠着的几份里交给 TD 那份");
    }
}
