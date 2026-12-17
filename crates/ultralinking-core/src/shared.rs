//! 共享显示器：同一块物理显示器接在几台电脑上（比如外星人接 Mac 和 True_Dragon，ASUS 接三台）。
//!
//! 「这块显示器此刻在显示哪台」只在这里判断一次，摘屏、接屏、启用、光标路线、面板显示都只读这里的结果。
//! 这里是纯逻辑：输入是各台的读数、用户的指定、本机屏的状态和时间，输出是每块显示器的归属和本机每块屏该怎么办。
//! 不碰系统、不碰网络，所以能按真实摆法写场景测试。
//!
//! 规则：
//! 1. 同一块显示器 = 各台电脑上同型号的那一块（每台只有一块这个型号才算，有两块分不清就不当共享屏）。
//! 2. 「在显示 X」的证据：X 亲自读出在显示自己，并且连着这么报够 [`STEADY`]（读不准的屏读数会一闪而过）。
//!    几台同时这么说：互相矛盾，维持原判（原判不在其中就不知道）。
//! 3. 归属一旦确知就一直算数，直到被推翻：X 自己读出切走了，或者另一台稳定地读出在显示它。
//!    读不出来 ≠ 切走了；X 掉线也不算（显示器多半还在显示它）。
//! 4. 用户亲手改了「给谁用」、只剩一份没标走：就算在显示那份（[`Owner::Sure`]，原因 userSet），
//!    直到之后有新的读数（读数和改的那一刻不一样了）再按读数来。改标记时软件会去切显示器的输入，读数要过一会儿才跟上。
//! 5. 推断：在线的其他各份都亲自读出「不在显示我」，只剩一份：多半在显示它（[`Owner::Likely`]）。
//!    推断只用来留着 / 接回 / 启用本机那份，不用来摘别的电脑的屏。
//! 6. 本机怎么办（只在能摘屏的系统上、协同开着时）：
//!    - 本机自己此刻读出在显示本机：一定用（绝不摘一块看得见的屏）；
//!    - 确知 / 推断在显示本机：用；确知在显示别的电脑：摘（自动摘，不去切显示器输入）；
//!    - 不知道：照用户的标记（标给别人 = 摘，没标 = 不动现状）。用户标给别人、刚出现的那份先等读数（最多 [`FRESH_WAIT`]）。
//! 7. 不是共享屏的屏：完全照用户的标记。

use crate::geometry::{same_monitor, Display};
use crate::monitor::Report;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// 别的电脑读出「在显示我」要连着报这么久才算
pub const STEADY: Duration = Duration::from_secs(3);
/// 标给别人、却刚出现在本机的屏：先等这么久的读数再决定摘不摘（免得摘掉一块正在看的屏）
pub const FRESH_WAIT: Duration = Duration::from_secs(2);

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
    /// 本机系统现在启用着的屏
    pub active: &'a HashSet<String>,
    /// 本机已经摘掉的屏
    pub parked: &'a HashSet<String>,
    /// 本机接着但没启用的显示器（型号名）
    pub idle: &'a [String],
    /// 本机能摘屏、协同开着
    pub can_act: bool,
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
    /// 本机屏第一次出现（启用着）的时刻
    seen: HashMap<String, Instant>,
    user_prev: Option<HashSet<String>>,
    /// 用户改标记定下的归属（型号键 → 电脑）和那一刻这块屏各份的读数：读数变了就不再作数
    declared: HashMap<String, (String, Vec<(bool, bool)>)>,
    /// 已经为它启用过的显示器（同一次归属只启用一次）
    woken: HashSet<String>,
    /// 共享显示器（型号键）→ 上次哪些在线的电脑系统里有它
    present_prev: HashMap<String, HashSet<String>>,
    /// "电脑|型号键"：这台电脑接这块显示器的那一路，显示器不在显示它时系统里就没有它（DP 常这样，切走就当拔掉了）。
    /// 亲眼见过它在线时消失又出现才记。这样的一份在系统里出现了 = 显示器在显示它（信号），不在 = 不在显示它
    drops: HashSet<String>,
    /// "电脑|型号键" → (见过它在线时出现, 见过它在线时消失)：两样都见过才记进 drops
    flips: HashMap<String, (bool, bool)>,
    /// 型号键：上次确知在显示的那台，它那一路刚从系统里消失（显示器切走了）。没新证据前别的电脑摘着的那份接回来
    moved_off: HashSet<String>,
    online_prev: HashSet<String>,
}

fn key(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

/// 把各台电脑上同一块显示器的几份归到一起（至少两台都有才算共享屏）
pub fn group(devs: &[Dev], idle: &[String], me: &str) -> Vec<Monitor> {
    let mut out: Vec<Monitor> = Vec::new();
    for d in devs {
        let mut mine: Vec<(String, String)> = d.displays.iter().map(|s| (s.id.clone(), s.name.clone())).collect();
        if d.id == me {
            // 接着没启用的那块也是本机的一份（屏 id 用 "idle:型号"）
            mine.extend(idle.iter().filter(|n| !d.displays.iter().any(|s| same_monitor(&s.name, n))).map(|n| (format!("idle:{n}"), n.clone())));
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
    /// 学到的「切走就消失」的那几路（存盘用）
    pub fn drops(&self) -> Vec<String> {
        let mut v: Vec<String> = self.drops.iter().cloned().collect();
        v.sort();
        v
    }

    pub fn set_drops(&mut self, v: impl IntoIterator<Item = String>) {
        self.drops = v.into_iter().collect();
    }

    /// 看各台系统里有没有这块显示器：在线时消失又出现过的那一路记进 drops
    fn learn_presence(&mut self, inp: &Input, monitors: &[Monitor]) {
        let mut known: HashSet<String> = self.present_prev.keys().cloned().collect();
        known.extend(monitors.iter().map(|m| key(&m.name)));
        for k in known {
            let now: HashSet<String> = inp
                .devs
                .iter()
                .filter(|d| d.online && d.displays.iter().filter(|s| key(&s.name) == k || same_monitor(&s.name, &k)).count() == 1)
                .map(|d| d.id.to_string())
                .collect();
            if let Some(prev) = self.present_prev.get(&k) {
                for d in prev.symmetric_difference(&now) {
                    // 两次都在线才算（掉线、刚连上不算）；出现、消失都亲眼见过才算（只出现一次可能是刚插上线）
                    if inp.devs.iter().any(|x| x.id == d && x.online) && self.online_prev.contains(d) {
                        let dk = format!("{d}|{k}");
                        let f = self.flips.entry(dk.clone()).or_default();
                        if now.contains(d) {
                            f.0 = true;
                        } else {
                            f.1 = true;
                        }
                        if f.0 && f.1 {
                            self.drops.insert(dk);
                        }
                    }
                }
            }
            self.present_prev.insert(k, now);
        }
        self.online_prev = inp.devs.iter().filter(|d| d.online).map(|d| d.id.to_string()).collect();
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
        let reported = |dev: &str, id: &str, here: bool| inp.reports.get(dev).is_some_and(|r| if here { r.here.contains(id) } else { r.away.contains(id) });
        self.here_since.retain(|k, _| k.split_once('/').is_some_and(|(d, i)| reported(d, i, true)));
        for (dev, r) in inp.reports {
            for id in &r.here {
                self.here_since.entry(format!("{dev}/{id}")).or_insert(now);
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

        self.seen.retain(|id, _| inp.active.contains(id));
        for id in inp.active {
            self.seen.entry(id.clone()).or_insert(now);
        }

        let online = |dev: &str| inp.devs.iter().any(|d| d.id == dev && d.online);
        let mut monitors = group(&inp.devs, inp.idle, inp.me);
        self.learn_presence(inp, &monitors);
        // 信号：切走就消失的那一路，在线的电脑里系统有它的（有它 = 在显示它）、没它的（= 不在显示它）
        let drops = self.drops.clone();
        let signal = |m: &Monitor| -> (Vec<String>, Vec<String>) {
            let k = key(&m.name);
            let mut has = Vec::new();
            let mut lacks = Vec::new();
            for d in inp.devs.iter().filter(|d| d.online && drops.contains(&format!("{}|{k}", d.id))) {
                if m.copies.iter().any(|(c, i)| c == d.id && !i.starts_with("idle:")) {
                    has.push(d.id.to_string());
                } else {
                    lacks.push(d.id.to_string());
                }
            }
            (has, lacks)
        };
        let snap = |m: &Monitor| m.copies.iter().map(|(d, i)| (reported(d, i, true), reported(d, i, false))).collect::<Vec<_>>();
        for m in monitors.iter_mut() {
            let k = key(&m.name);
            let prev = self.owners.get(&k).cloned().unwrap_or(Owner::Unknown);
            if m.copies.iter().any(|(d, i)| changed.contains(&format!("{d}/{i}"))) {
                let left: Vec<&(String, String)> = m.copies.iter().filter(|(d, i)| !inp.user_away.contains(&format!("{d}/{i}"))).collect();
                match left.as_slice() {
                    [(d, _)] => {
                        self.declared.insert(k.clone(), (d.clone(), snap(m)));
                    }
                    _ => {
                        self.declared.remove(&k);
                    }
                }
            }
            if let Some((d, at)) = self.declared.get(&k) {
                if *at == snap(m) {
                    let o = Owner::Sure(d.clone());
                    self.owners.insert(k.clone(), o.clone());
                    if prev.dev() != o.dev() {
                        self.woken.remove(&k);
                    }
                    m.owner = o;
                    m.why = "userSet";
                    continue;
                }
                // 读数变了：按读数来；之前的「在显示我」从现在起重新计时
                self.declared.remove(&k);
                for (d, i) in &m.copies {
                    if let Some(t) = self.here_since.get_mut(&format!("{d}/{i}")) {
                        *t = (*t).max(now);
                    }
                }
            }
            // 稳定地读出「在显示我」的
            let mut steady: Vec<&str> = Vec::new();
            for (dev, id) in &m.copies {
                if let Some(t) = self.here_since.get(&format!("{dev}/{id}")) {
                    if now.duration_since(*t) >= STEADY {
                        steady.push(dev);
                    } else {
                        recheck(*t + STEADY, &mut plan);
                    }
                }
            }
            let away_by_self = |dev: &str| m.copies.iter().any(|(d, i)| d == dev && !reported(d, i, true) && reported(d, i, false));
            let (sig_has, sig_lacks) = signal(m);
            let (owner, why) = if steady.len() == 1 {
                (Owner::Sure(steady[0].to_string()), "readsHere")
            } else if steady.len() > 1 {
                match prev.dev().filter(|p| steady.contains(p)) {
                    Some(p) => (Owner::Sure(p.to_string()), "conflictKeep"),
                    None => (Owner::Unknown, "conflict"),
                }
            } else {
                match &prev {
                    // 读不出输入时看信号：切走就消失的那一路，只有一台的系统里有它 → 在显示那台
                    _ if sig_has.len() == 1 && m.copies.iter().any(|(d, _)| *d == sig_has[0]) => (Owner::Sure(sig_has[0].clone()), "signal"),
                    // 确知的归属跟着证据走：它那份还读得出「在显示我」才算数（偶尔不回话由读的那边先留着上次的结论）；
                    // 证据没了（读出切走了，或者读数变得说不清）就重新判
                    Owner::Sure(p) if online(p) && !away_by_self(p) && m.copies.iter().any(|(d, i)| d == p && reported(d, i, true)) => (prev.clone(), "keep"),
                    _ => {
                        // 推断：在线的其他各份都读出不在显示自己，只剩一份
                        let left: Vec<&(String, String)> = m.copies.iter().filter(|(d, i)| !(online(d) && reported(d, i, false))).collect();
                        // 切走就消失的那一路此刻没了：也是「不在显示它」的证据
                        let anyone_away = m.copies.iter().any(|(d, i)| online(d) && reported(d, i, false)) || !sig_lacks.is_empty();
                        match left.as_slice() {
                            [(d, _)] if anyone_away && online(d) => (Owner::Likely(d.clone()), "othersAway"),
                            _ => (Owner::Unknown, "unknown"),
                        }
                    }
                }
            };
            // 信号说切走了：上次在显示的那台，它那一路此刻消失了
            let (owner, why) = match (&owner, &prev) {
                // 用户上次的选择被信号推翻：选的那台此刻没有它，留下的几份又都标着「给别人」→ 不照标记，面板问用户
                (Owner::Unknown, _)
                    if !sig_lacks.is_empty()
                        && m.copies.iter().all(|(d, i)| i.starts_with("idle:") || inp.user_away.contains(&format!("{d}/{i}"))) =>
                {
                    if matches!(&prev, Owner::Sure(p) if sig_lacks.contains(p)) {
                        self.moved_off.insert(k.clone());
                    }
                    (Owner::Unknown, "pinAbsent")
                }
                (Owner::Unknown, Owner::Sure(p)) if sig_lacks.contains(p) => {
                    self.moved_off.insert(k.clone());
                    (Owner::Unknown, "signalGone")
                }
                (Owner::Unknown, _) if self.moved_off.contains(&k) => (Owner::Unknown, "signalGone"),
                _ => {
                    self.moved_off.remove(&k);
                    (owner, why)
                }
            };
            self.owners.insert(k.clone(), owner.clone());
            if owner.dev() != prev.dev() {
                self.woken.remove(&k);
            }
            m.owner = owner;
            m.why = why;
        }
        self.owners.retain(|k, _| monitors.iter().any(|m| key(&m.name) == *k));
        self.moved_off.retain(|k| monitors.iter().any(|m| key(&m.name) == *k));
        self.declared.retain(|k, _| monitors.iter().any(|m| key(&m.name) == *k));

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
            } else if m.why == "userSet" {
                // 用户刚定了给谁用：照办（软件会去切显示器输入）
                (if m.owner.dev() == Some(inp.me) { Want::Use } else { Want::Park }, "userSet")
            } else if reported(inp.me, id, true) {
                (Want::Use, "iReadHere")
            } else {
                match &m.owner {
                    Owner::Sure(o) | Owner::Likely(o) if o == inp.me => (Want::Use, "showsMe"),
                    Owner::Sure(_) => (Want::Park, "showsOther"),
                    _ if user_says_away && m.why != "pinAbsent" => {
                        let fresh = !inp.parked.contains(id) && self.seen.get(id).is_some_and(|t| now.duration_since(*t) < FRESH_WAIT);
                        if fresh {
                            recheck(self.seen[id] + FRESH_WAIT, &mut plan);
                            (Want::Leave, "freshWait")
                        } else {
                            (Want::Park, "userMarked")
                        }
                    }
                    _ => (Want::Leave, "unknown"),
                }
            };
            let park = match want {
                Want::Park => true,
                Want::Use => false,
                // 不知道：没能力动的照用户标记（和以前一样），能动的维持现状
                Want::Leave => {
                    if inp.can_act {
                        // 摘的理由（显示器在显示那台）已经不成立：接回来，回到没判断前的样子
                        inp.parked.contains(id) && m.why != "signalGone" && m.why != "pinAbsent"
                    } else {
                        user_says_away
                    }
                }
            };
            if park {
                plan.park.insert(id.clone());
                if !user_says_away {
                    plan.auto.insert(id.clone());
                }
            }
            plan.mine.push((id.clone(), want, why));
        }

        // 接着没启用的那份：确知 / 推断在显示本机就启用（同一次归属只启用一次）
        if inp.can_act {
            for m in &monitors {
                let Some((_, id)) = m.copies.iter().find(|(d, i)| d == inp.me && i.starts_with("idle:")) else { continue };
                if m.owner.dev() == Some(inp.me) {
                    let k = key(&m.name);
                    if self.woken.insert(k) {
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

    struct World {
        mac: Vec<Display>,
        td: Vec<Display>,
        lex: Vec<Display>,
        online: HashSet<&'static str>,
        reports: HashMap<String, Report>,
        away: HashSet<String>,
        parked: HashSet<String>,
        idle: Vec<String>,
        t0: Instant,
        tr: Tracker,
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
                parked: HashSet::new(),
                idle: vec![],
                t0: Instant::now(),
                tr: Tracker::default(),
            }
        }

        fn say(&mut self, dev: &str, here: &[&str], away: &[&str]) {
            self.reports.insert(dev.into(), Report { here: here.iter().map(|s| s.to_string()).collect(), away: away.iter().map(|s| s.to_string()).collect() });
        }

        /// 以 me 的身份在 t 秒时算一次
        fn at(&mut self, me: &str, secs: f32) -> Plan {
            let all = [("mac", &self.mac), ("td", &self.td), ("lex", &self.lex)];
            let devs: Vec<Dev> = all.iter().map(|(id, ds)| Dev { id, online: self.online.contains(id), displays: ds.as_slice() }).collect();
            let mine = all.iter().find(|(id, _)| *id == me).unwrap().1;
            let active: HashSet<String> = mine.iter().map(|s| s.id.clone()).filter(|i| !self.parked.contains(i)).collect();
            let inp = Input {
                me,
                devs,
                reports: &self.reports,
                user_away: &self.away,
                active: &active,
                parked: &self.parked,
                idle: &self.idle,
                can_act: true,
                now: self.t0 + Duration::from_secs_f32(secs),
            };
            let p = self.tr.step(&inp);
            self.parked = p.park.clone();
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
        let g = group(&devs, &[], "td");
        // 外星人两份、ASUS 三份；内建屏和「Display 1」不算
        assert_eq!(g.len(), 2);
        let asus = g.iter().find(|m| m.name.contains("ASUS")).unwrap();
        assert_eq!(asus.copies.len(), 3);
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
        // 外星人从 Mac 切到 TD：Mac（DP，高字节精确到口）读出切走 → TD 那份（摘着，读不到）接回
        let mut w = World::new();
        w.say("mac", &["4"], &[]);
        w.at("td", 0.0);
        assert_eq!(w.at("td", 3.5).park, set(&["DISPLAY6"]));
        w.say("mac", &[], &["4"]);
        let p = w.at("td", 5.0);
        assert!(p.park.is_empty(), "其他各份都读出不在显示自己，只剩 TD");
        assert_eq!(p.monitor_of("td", "DISPLAY6").unwrap().owner, Owner::Likely("td".into()));
        // 接回来以后 TD 一时读不出：还是推断在显示 TD，不摘
        assert!(w.at("td", 6.0).park.is_empty());
        // 切回 Mac：Mac 稳定读出在显示 Mac → 再摘
        w.say("mac", &["4"], &[]);
        assert!(w.at("td", 8.0).park.is_empty());
        assert_eq!(w.at("td", 11.1).park, set(&["DISPLAY6"]));
    }

    #[test]
    fn same_interface_without_proof_touches_nothing() {
        // 12-14：Mac 和 LexZeon 都用 HDMI 接 ASUS，读不出到底是谁（verdict 不下结论）→ 谁也不摘
        let mut w = World::new();
        w.say("td", &[], &["DISPLAY5"]);
        for me in ["lex", "mac", "td"] {
            w.parked.clear();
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
        w.say("td", &["DISPLAY6"], &[]);
        assert!(w.at("td", 4.0).park.is_empty(), "两边矛盾时，本机看得见的屏不摘");
    }

    #[test]
    fn user_pin_is_followed_until_reading_says_otherwise() {
        // 用户把外星人指定给 Mac（TD 那份标走）
        let mut w = World::new();
        w.away.insert("td/DISPLAY6".into());
        // 一开始就标着（启动时）：不知道归属，刚出现的标走屏先等读数
        let p = w.at("td", 0.0);
        assert!(p.park.is_empty(), "刚出现的标走屏先等读数");
        assert!(p.recheck.is_some());
        assert_eq!(w.at("td", 2.5).park, set(&["DISPLAY6"]));
        assert!(w.at("td", 2.5).auto.is_empty(), "用户标的：要切显示器输入");
        // 用户按显示器按钮切回 TD，Windows 自己启用、TD 读出在显示自己：照用（不摘看得见的屏）
        w.parked.clear();
        w.say("td", &["DISPLAY6"], &[]);
        assert!(w.at("td", 30.0).park.is_empty());
    }

    #[test]
    fn user_change_wins_for_a_while() {
        let mut w = World::new();
        w.say("mac", &["4"], &[]);
        w.at("td", 0.0);
        assert_eq!(w.at("td", 4.0).park, set(&["DISPLAY6"]));
        // 用户把外星人指定给 TD（Mac 那份标走）：马上照办，哪怕 Mac 还读着在显示自己（软件去切显示器输入）
        w.away.insert("mac/4".into());
        let p = w.at("mac", 5.0);
        assert!(p.user);
        assert_eq!(p.park, set(&["4"]));
        assert_eq!(p.monitor_of("td", "DISPLAY6").unwrap().owner, Owner::Sure("td".into()));
        assert_eq!(w.at("mac", 60.0).park, set(&["4"]), "读数没变就一直照用户的");
        // 输入没切过去（显示器不支持切）：TD 读出外星人不在显示 TD，有了新读数 → 按读数来：只剩 Mac，Mac 用回来
        w.say("td", &[], &["DISPLAY6"]);
        let p = w.at("mac", 61.0);
        assert!(p.park.is_empty());
        assert_eq!(p.monitor_of("mac", "4").unwrap().owner, Owner::Likely("mac".into()));
    }

    /// 12-17 真机：ASUS 切到 TD（TD 走 DP：切走时 Windows 里就没有它，切过来才出现）。LexZeon、Mac 走 HDMI，
    /// 线一直「接着」，读不出输入（LexZeon 以为自己连着，其实黑屏）。TD 的系统里出现了 ASUS = 在显示 TD：
    /// LexZeon 那份摘掉（假连接算没在显示），Mac 那份光标不进；切走后 TD 那份消失，不再算 TD 的
    #[test]
    fn signal_from_a_link_that_drops_when_not_shown() {
        let mut w = World::new();
        let asus_td = w.td.iter().find(|s| s.id == "DISPLAY5").cloned().unwrap();
        // 一开始 ASUS 不在 TD（TD 系统里没有它）
        w.td.retain(|s| s.id != "DISPLAY5");
        assert_eq!(w.at("lex", 0.0).monitor_of("lex", "DISPLAY2").unwrap().owner, Owner::Unknown);
        // 用户按按钮切到 TD：TD 的 Windows 里出现了 ASUS（第一次见到，还不知道这一路切走就消失）
        w.td.push(asus_td.clone());
        let p = w.at("lex", 1.0);
        assert!(w.tr.drops().is_empty(), "只出现过一次可能是刚插上线，不算");
        assert!(p.park.is_empty());
        // 切走：TD 那份又没了 → 学到 TD 这一路「切走就消失」
        w.td.retain(|s| s.id != "DISPLAY5");
        w.at("lex", 2.0);
        // 再切到 TD：出现 = 在显示 TD
        w.td.push(asus_td.clone());
        let p = w.at("lex", 3.0);
        let m = p.monitor_of("lex", "DISPLAY2").unwrap();
        assert_eq!((m.owner.clone(), m.why), (Owner::Sure("td".into()), "signal"));
        assert_eq!(p.park, set(&["DISPLAY2"]), "LexZeon 的假连接要摘掉");
        assert!(p.away("mac", "5"), "Mac 那份光标不进");
        // 学到的能存盘再读回
        let saved = w.tr.drops();
        assert_eq!(saved, vec!["td|asuspa279".to_string()]);
        // 切走：TD 那份消失 → 不再算 TD 的；Mac、LexZeon 都读不出 → 不知道（问用户 / 照用户上次的选择）
        w.td.retain(|s| s.id != "DISPLAY5");
        let p = w.at("lex", 4.0);
        assert!(p.monitor_of("lex", "DISPLAY2").unwrap().owner.dev() != Some("td"));
        w.parked = set(&["DISPLAY2"]);
        let p = w.at("lex", 5.0);
        assert!(p.park.is_empty(), "摘的理由没了：LexZeon 那份接回来，回到判断前的样子");
        // 掉线 / 重连时的出现消失不算学到
        let mut t = Tracker::default();
        t.set_drops(saved);
        assert_eq!(t.drops(), vec!["td|asuspa279".to_string()]);
    }

    /// 用户上次选了「仅 TD」（Mac、LexZeon 那份标着给别人），可 TD 那一路此刻没有它（显示器按按钮切到别处了）：
    /// 证据推翻了上次的选择 → 不照标记摘 / 跳过，面板问用户
    #[test]
    fn pin_proven_wrong_by_signal_is_not_followed() {
        let mut w = World::new();
        w.tr.set_drops(["td|asuspa279".to_string()]);
        w.away = set(&["mac/5", "lex/DISPLAY2"]);
        // TD 有它：和标记一致，LexZeon 摘
        let p = w.at("lex", 0.0);
        assert_eq!(p.park, set(&["DISPLAY2"]));
        w.parked = set(&["DISPLAY2"]);
        // 按显示器按钮切走：TD 那份消失
        let asus_td = w.td.iter().find(|s| s.id == "DISPLAY5").cloned().unwrap();
        w.td.retain(|s| s.id != "DISPLAY5");
        let p = w.at("lex", 1.0);
        assert!(p.park.is_empty(), "TD 没有它了：标记被推翻，LexZeon 那份接回");
        let m = p.monitor_of("lex", "DISPLAY2").unwrap();
        assert_eq!((m.owner.clone(), m.why), (Owner::Unknown, "pinAbsent"));
        // 切回 TD：又照标记
        w.parked.clear();
        w.td.push(asus_td);
        let p = w.at("lex", 2.0);
        assert_eq!(p.park, set(&["DISPLAY2"]));
    }

    #[test]
    fn going_offline_is_not_a_dropping_link() {
        let mut w = World::new();
        w.at("lex", 0.0);
        w.online.remove("td");
        w.at("lex", 1.0);
        w.online.insert("td");
        w.at("lex", 2.0);
        assert!(w.tr.drops().is_empty(), "{:?}", w.tr.drops());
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
        assert_eq!(w.at("td", 1.0).wake, vec!["AW2726DL".to_string()]);
        assert!(w.at("td", 2.0).wake.is_empty(), "同一次只启用一次");
        // ASUS 没人读出切走：不跟着启用
        w.idle.push("ASUS PA279".into());
        assert!(w.at("td", 3.0).wake.is_empty());
    }

    #[test]
    fn mac_cannot_detach_only_routes() {
        let mut w = World::new();
        w.say("td", &["DISPLAY6"], &[]);
        w.at("mac", 0.0);
        let all = [("mac", &w.mac), ("td", &w.td), ("lex", &w.lex)];
        let devs: Vec<Dev> = all.iter().map(|(id, ds)| Dev { id, online: true, displays: ds.as_slice() }).collect();
        let active = set(&["1", "4", "5"]);
        let empty = HashSet::new();
        let inp = Input { me: "mac", devs, reports: &w.reports, user_away: &empty, active: &active, parked: &empty, idle: &[], can_act: false, now: w.t0 + Duration::from_secs(4) };
        let p = w.tr.step(&inp);
        assert!(p.park.is_empty());
        assert!(p.away("mac", "4"), "光标不进 Mac 那份");
        assert!(p.shows("td", "DISPLAY6"), "叠着的几份里交给 TD 那份");
    }
}
