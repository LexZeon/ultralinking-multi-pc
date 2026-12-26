//! 引擎里 AI 助手那一部分：经由本机看、操作任意一台连上的电脑。规则见 [`crate::agent`]。
//!
//! 走的和总览「直接操作」同一套消息（Watch/Frame、Enter/Point/Button/Wheel/Key），所以和排列无关，
//! 版本 ≥ 5 的电脑另外支持粘贴文字、读剪贴板、「AI 正在操作」提示和对方急停。

use super::*;
use crate::agent::{self, Access, Level};
use crate::proto::{VERSION_AGENT, VERSION_ASCII};
use serde_json::{json, Value};
use tokio::sync::oneshot;

pub type Reply = oneshot::Sender<Value>;

/// 截屏最多等多久
const SHOT_TIMEOUT: Duration = Duration::from_secs(8);
const CLIP_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, PartialEq)]
pub enum AgentOp {
    /// 光标移到 (x, y)：单位是这块屏在助手截图里的像素
    Point { display: String, x: f64, y: f64 },
    Button { b: u8, down: bool },
    /// 1/120 格，正数 = 向上 / 向右
    Wheel { dx: i32, dy: i32 },
    /// USB HID 键码，按那台电脑上的实际键（⌘ 就是 ⌘，不做 Mac/Windows 对调）
    Key { hid: u16, down: bool },
    /// 打一段文字：逐个键按下、抬起，和真键盘一样（只限键盘上有的字符）
    Text(String),
    /// 打字前后：把那台的输入法临时切到英文 / 切回原来的
    Ascii(bool),
    /// 粘贴一段文字（辅助：中文、表情这些键盘上没有的字）
    Paste(String),
    /// 鼠标相对移动（逻辑点），和真鼠标一样；游戏里转视角用它
    Motion { dx: f32, dy: f32 },
}

pub enum AgentCmd {
    /// 授权情况：每台电脑现在的级别
    Access,
    /// 人（面板或亲手敲的命令行）改授权。dev = 电脑 id 或 "all"
    Allow { dev: String, level: Level, hours: Option<f64>, by: String },
    /// 最近的日志
    Log { n: usize },
    /// 一次动作开始：查授权、记日志、需要操作时接管那台的键鼠。at = 第一个落点（截图像素）
    Begin { dev: String, display: Option<String>, what: String, detail: Value, need: Level, at: Option<(f64, f64)> },
    Op { dev: String, op: AgentOp },
    /// zoom：只截这一块（截图像素：x, y, w, h），看小字用；坐标仍按整屏截图算
    Shot { dev: String, display: Option<String>, zoom: Option<[f64; 4]> },
    ClipGet { dev: String },
    ClipSet { dev: String, text: String },
    /// 助手说用完了：马上把那台的键鼠还回去
    End,
    /// 助手请人给授权：把面板打开到「助手能做什么」，标出那台和想要的级别（授权仍要人点）
    RequestAccess { dev: Option<String>, level: Level, why: String },
    /// 内部：本机截屏线程量好的图大小
    Space { dev: String, display: String, w: u32, h: u32 },
}

struct PendingShot {
    zoom: Option<[f64; 4]>,
    space: (u32, u32),
    dev: String,
    display: String,
    region: Option<[f32; 4]>,
    /// 界面原来就在看这块屏：截完把清晰度还给它
    prior: Option<Want>,
    /// 这个大小的帧是界面那一路的旧帧，不要
    skip: Option<(u32, u32)>,
    seen: u32,
    /// 已经因为第一帧几乎全黑重要过一次
    retried: bool,
    at: Instant,
    reply: Reply,
}

#[derive(Default)]
pub struct AgentState {
    pub(super) access: Access,
    /// 助手正在操作的电脑（可能是本机）和最后一次动作的时间
    pub(super) ctl: Option<(String, Instant)>,
    /// 每块屏的坐标空间 = 助手最近一次整屏截图的大小
    space: HashMap<(String, String), (u32, u32)>,
    shots: Vec<PendingShot>,
    #[allow(clippy::type_complexity)]
    last_dims: HashMap<(String, String), (u32, u32, Option<[f32; 4]>)>,
    clip_waits: Vec<(String, Reply, Instant)>,
    /// 被控方：AI 正经由这台电脑操作本机
    pub(super) here: Option<String>,
    /// 本机的输入法被 AI 打字临时切成了英文，还没切回
    pub(super) ascii: bool,
}

impl AgentState {
    pub(super) fn new(access: Access) -> AgentState {
        AgentState { access, ..Default::default() }
    }
}

fn err(code: &str, hint: impl Into<String>) -> Value {
    json!({ "ok": false, "error": code, "hint": hint.into() })
}

impl Engine {
    pub(super) fn agent_cmd(&mut self, c: AgentCmd, reply: Option<Reply>) {
        let answer = |r: Option<Reply>, v: Value| {
            if let Some(r) = r {
                let _ = r.send(v);
            }
        };
        match c {
            AgentCmd::Access => answer(reply, self.agent_access_view()),
            AgentCmd::Allow { dev, level, hours, by } => {
                let dev = if dev == "all" || dev == "*" { "all".to_string() } else { self.agent_resolve(&dev).unwrap_or(dev) };
                self.agent.access.set(&dev, level, hours);
                self.agent.access.save(&self.cfg.dir);
                let name = if dev == "all" { "all".to_string() } else { self.name_of(&dev) };
                agent::log(&self.cfg.dir, json!({ "t": now_ms(), "act": "allow", "dev": dev, "name": name, "level": level.as_str(), "hours": hours, "by": by }));
                if level < Level::Control {
                    if let Some((d, _)) = self.agent.ctl.clone() {
                        if self.agent.access.level(&d, now_ms()) < Level::Control {
                            self.agent_release();
                        }
                    }
                }
                self.publish_agent();
                answer(reply, self.agent_access_view());
            }
            AgentCmd::Log { n } => answer(reply, json!({ "ok": true, "log": agent::read_log(&self.cfg.dir, n) })),
            AgentCmd::Begin { dev, display, what, detail, need, at } => {
                let v = self.agent_begin(&dev, display.as_deref(), &what, detail, need, at);
                answer(reply, v);
            }
            AgentCmd::Op { dev, op } => {
                let v = self.agent_op(&dev, op);
                answer(reply, v);
            }
            AgentCmd::Shot { dev, display, zoom } => {
                if let Some(r) = reply {
                    self.agent_shot(&dev, display.as_deref(), zoom, r);
                }
            }
            AgentCmd::ClipGet { dev } => {
                if let Some(r) = reply {
                    self.agent_clip_get(&dev, r);
                }
            }
            AgentCmd::ClipSet { dev, text } => {
                let v = self.agent_clip_set(&dev, text);
                answer(reply, v);
            }
            AgentCmd::RequestAccess { dev, level, why } => {
                let id = dev.as_deref().and_then(|d| self.agent_resolve(d));
                if dev.is_some() && id.is_none() {
                    answer(reply, err("unknownComputer", "use list_computers for ids and names"));
                    return;
                }
                let name = id.as_ref().map(|i| self.name_of(i));
                let why: String = why.chars().take(200).collect();
                agent::log(&self.cfg.dir, json!({ "t": now_ms(), "act": "requestAccess", "dev": id, "name": name, "level": level.as_str() }));
                self.notify(Notice::AgentAccessRequested { dev: id, name, level: level.as_str().into(), why });
                answer(reply, json!({ "ok": true, "hint": "The panel is open on the person's screen at 'What assistants may do'. Tell them what you need and wait; check agent_access again after they answer." }));
            }
            AgentCmd::End => {
                self.agent_release();
                answer(reply, json!({ "ok": true }));
            }
            AgentCmd::Space { dev, display, w, h } => {
                self.agent.space.insert((dev, display), (w, h));
            }
        }
    }

    /// 电脑 id、名字（不分大小写）或 "this"/"local" → id
    pub(super) fn agent_resolve(&self, dev: &str) -> Option<String> {
        let d = dev.trim();
        if d.is_empty() || ["this", "local", "self", "here"].contains(&d.to_ascii_lowercase().as_str()) || d == self.me.id {
            return Some(self.me.id.clone());
        }
        if self.trusted.contains_key(d) {
            return Some(d.to_string());
        }
        if d.eq_ignore_ascii_case(&self.me.name) {
            return Some(self.me.id.clone());
        }
        self.trusted.values().find(|p| p.name.eq_ignore_ascii_case(d)).map(|p| p.id.clone())
    }

    fn agent_displays(&self, dev: &str) -> Vec<Display> {
        if dev == self.me.id {
            self.me.displays.clone()
        } else {
            self.trusted.get(dev).map(|p| p.displays.clone()).unwrap_or_default()
        }
    }

    /// 屏 id 不给时用主屏（左上角在原点的那块），没有就第一块
    fn agent_display(&self, dev: &str, display: Option<&str>) -> Result<Display, Value> {
        let ds = self.agent_displays(dev);
        let found = match display.filter(|s| !s.is_empty()) {
            Some(id) => ds.iter().find(|d| d.id == id || d.name.eq_ignore_ascii_case(id)).cloned(),
            None => ds.iter().find(|d| d.x == 0 && d.y == 0).or(ds.first()).cloned(),
        };
        found.ok_or_else(|| err("noDisplay", format!("no such screen; screens: {}", ds.iter().map(|d| d.id.as_str()).collect::<Vec<_>>().join(", "))))
    }

    fn agent_space(&self, dev: &str, d: &Display) -> (u32, u32) {
        self.agent.space.get(&(dev.to_string(), d.id.clone())).copied().unwrap_or_else(|| agent::shot_size(d.width, d.height, agent::SHOT_MAX))
    }

    pub(super) fn peer_version(&self, dev: &str) -> Option<u16> {
        self.sessions.get(dev).and_then(|c| self.conns.get(c)).map(|c| c.version)
    }

    fn agent_access_view(&self) -> Value {
        let now = now_ms();
        let a = &self.agent.access;
        let mut devs = vec![json!({ "id": self.me.id, "name": self.me.name, "local": true, "online": true, "level": a.level(&self.me.id, now).as_str() })];
        let mut peers: Vec<_> = self.trusted.values().collect();
        peers.sort_by(|x, y| x.name.cmp(&y.name));
        for p in peers {
            devs.push(json!({ "id": p.id, "name": p.name, "local": false, "online": self.sessions.contains_key(&p.id), "level": a.level(&p.id, now).as_str() }));
        }
        json!({
            "ok": true,
            "all": if a.expired(now) { "off" } else { a.all.as_str() },
            "untilMs": a.until_ms.filter(|_| !a.expired(now)),
            "devices": devs,
            "operating": self.agent.ctl.as_ref().map(|(d, _)| d.clone()),
        })
    }

    pub(super) fn publish_agent(&self) {
        self.notify(Notice::AgentAccess);
    }

    fn agent_denied(&self, dev: &str, need: Level) -> Value {
        let have = self.agent.access.level(dev, now_ms());
        err(
            "notAllowed",
            format!(
                "The person has not allowed AI assistants to {} {} (current: {}). Call request_access (CLI: agent request) to open the panel for them, tell them what you need, and wait: only they can allow it there.",
                if need == Level::Control { "operate" } else { "see" },
                self.name_of(dev),
                have.as_str()
            ),
        )
    }

    /// 一次动作开始；没成的也记日志（带原因）
    pub(super) fn agent_begin(&mut self, dev: &str, display: Option<&str>, what: &str, detail: Value, need: Level, at: Option<(f64, f64)>) -> Value {
        let v = self.agent_begin_inner(dev, display, what, detail, need, at);
        if v["ok"] != true {
            let id = self.agent_resolve(dev).unwrap_or_else(|| dev.to_string());
            agent::log(&self.cfg.dir, json!({ "t": now_ms(), "act": what, "dev": id, "name": self.name_of(&id), "ok": false, "error": v["error"] }));
        }
        v
    }

    fn agent_begin_inner(&mut self, dev: &str, display: Option<&str>, what: &str, detail: Value, need: Level, at: Option<(f64, f64)>) -> Value {
        let Some(dev) = self.agent_resolve(dev) else { return err("unknownComputer", "use list_computers for ids and names") };
        if self.agent.access.level(&dev, now_ms()) < need {
            return self.agent_denied(&dev, need);
        }
        let d = match self.agent_display(&dev, display) {
            Ok(d) => d,
            Err(e) => return e,
        };
        let local = dev == self.me.id;
        if !local && !self.collab {
            // 协同开关所有电脑同步：本机关着，对方也关着，看屏和操作都会被拒
            return err("collabOff", "shared control is off; ask the person whether to turn it on (set_collaboration)");
        }
        if need == Level::Control {
            if !local && !self.sessions.contains_key(&dev) {
                return err("offline", format!("{} is offline", self.name_of(&dev)));
            }
            if local && !self.collab {
                // 协同关着时本机的键鼠注入没启动
                return err("collabOff", "shared control is off; ask the person whether to turn it on (set_collaboration)");
            }
            if local && !self.input_ok {
                return err("permission", "this computer has not given UltraLinking permission to control the keyboard and mouse");
            }
            if local {
                if let Focus::Remote { peer, .. } = &self.focus {
                    return err("busy", format!("the person's keyboard and mouse are on {} right now", self.name_of(peer)));
                }
            }
        }
        // 截图要等画面真的回来才算成功，成功/失败都在那边记
        if what != "screenshot" {
            agent::log(&self.cfg.dir, json!({ "t": now_ms(), "act": what, "dev": dev, "name": self.name_of(&dev), "display": d.id, "detail": detail, "ok": true }));
        }
        if need == Level::Control {
            let sys = at.map(|(x, y)| self.agent_to_sys(&dev, &d, x, y));
            self.agent_take(&dev, &d, sys);
        }
        let (w, h) = self.agent_space(&dev, &d);
        let os = if local { self.me.os.clone() } else { self.trusted.get(&dev).map(|p| p.os.clone()).unwrap_or_default() };
        json!({ "ok": true, "id": dev, "name": self.name_of(&dev), "os": os, "display": d.id, "space": [w, h] })
    }

    fn agent_to_sys(&self, dev: &str, d: &Display, x: f64, y: f64) -> (i32, i32) {
        let (sw, sh) = self.agent_space(dev, d);
        let nx = (x / sw.max(1) as f64).clamp(0.0, 0.9999);
        let ny = (y / sh.max(1) as f64).clamp(0.0, 0.9999);
        (d.x + (nx * d.width as f64) as i32, d.y + (ny * d.height as f64) as i32)
    }

    /// 接管那台的键鼠（已经在管就只更新时间）
    fn agent_take(&mut self, dev: &str, d: &Display, at: Option<(i32, i32)>) {
        let same = self.agent.ctl.as_ref().is_some_and(|(c, _)| c == dev);
        if !same {
            self.agent_release();
            if dev != self.me.id {
                if self.peer_version(dev).is_some_and(|v| v >= VERSION_AGENT) {
                    self.send(dev, Msg::Agent { on: true });
                }
                // 人自己的键鼠就在那台上时不用再接管
                let mine = matches!(&self.focus, Focus::Remote { peer, .. } if peer == dev) || self.view_ctl.as_deref() == Some(dev);
                if !mine {
                    match at {
                        Some((x, y)) => {
                            self.send(dev, Msg::Enter { display: d.id.clone(), x, y });
                        }
                        None if self.peer_version(dev).is_some_and(|v| v >= VERSION_AGENT) => {
                            self.send(dev, Msg::EnterHere);
                        }
                        None => {
                            let (x, y) = (d.x + d.width as i32 / 2, d.y + d.height as i32 / 2);
                            self.send(dev, Msg::Enter { display: d.id.clone(), x, y });
                        }
                    }
                }
            }
            self.hub.set_esc_watch(true);
            let name = self.name_of(dev);
            self.notify(Notice::AgentDriving { dev: Some(dev.to_string()), name: Some(name), local: dev == self.me.id });
        }
        self.agent.ctl = Some((dev.to_string(), Instant::now()));
    }

    /// 把助手正在操作的那台的键鼠还回去
    pub(super) fn agent_release(&mut self) {
        let Some((dev, _)) = self.agent.ctl.take() else { return };
        if dev != self.me.id {
            if self.peer_version(&dev).is_some_and(|v| v >= VERSION_AGENT) {
                self.send(&dev, Msg::Agent { on: false });
            }
            let mine = matches!(&self.focus, Focus::Remote { peer, .. } if *peer == dev) || self.view_ctl.as_deref() == Some(&dev);
            if !mine {
                self.send(&dev, Msg::Release);
            }
        } else {
            self.injector.release_all();
        }
        if self.view_ctl.is_none() && self.view_armed.is_none() {
            self.hub.set_esc_watch(false);
        }
        self.notify(Notice::AgentDriving { dev: None, name: None, local: false });
    }

    fn agent_op(&mut self, dev: &str, op: AgentOp) -> Value {
        let Some(dev) = self.agent_resolve(dev) else { return err("unknownComputer", "") };
        if self.agent.access.level(&dev, now_ms()) < Level::Control {
            return self.agent_denied(&dev, Level::Control);
        }
        if self.agent.ctl.as_ref().map(|(d, _)| d.as_str()) != Some(dev.as_str()) {
            return err("stopped", "control of that computer ended (the person pressed the emergency stop, or it went offline); start the action again");
        }
        self.agent.ctl = Some((dev.clone(), Instant::now()));
        let local = dev == self.me.id;
        let other_os = if local { self.me.os.clone() } else { self.trusted.get(&dev).map(|p| p.os.clone()).unwrap_or_default() };
        match op {
            AgentOp::Point { display, x, y } => {
                let d = match self.agent_display(&dev, Some(&display)) {
                    Ok(d) => d,
                    Err(e) => return e,
                };
                let (sx, sy) = self.agent_to_sys(&dev, &d, x, y);
                if local {
                    self.injector.point(sx, sy);
                } else {
                    self.send(&dev, Msg::Point { x: sx, y: sy });
                }
            }
            AgentOp::Button { b, down } => {
                if local {
                    self.injector.button(b, down);
                } else {
                    self.send(&dev, Msg::Button { b, down });
                }
            }
            AgentOp::Wheel { dx, dy } => {
                if local {
                    self.injector.wheel(dx, dy);
                } else {
                    self.send(&dev, Msg::Wheel { dx, dy });
                }
            }
            AgentOp::Key { hid, down } => {
                if local {
                    self.injector.key(hid, down);
                } else {
                    // 对方收到会把 ⌘/Ctrl 对调（给人用的手感）；助手说的是那台上的实际键，先调一次抵消
                    let swap = other_os != self.me.os && (other_os == "macos" || self.me.os == "macos");
                    self.send(&dev, Msg::Key { hid: if swap { keymap::swap_cmd_ctrl(hid) } else { hid }, down });
                }
            }
            AgentOp::Text(text) => {
                if let Some(c) = text.chars().find(|c| *c != '\r' && agent::char_hid(*c).is_none()) {
                    return err("notOnKeyboard", format!("{c:?} is not a key on the keyboard; type_text presses real keys only. Use paste_text for Chinese, emoji and other characters"));
                }
                for c in text.chars().filter(|c| *c != '\r') {
                    let Some((hid, shift)) = agent::char_hid(c) else { continue };
                    let mut press = |hid: u16, down: bool| {
                        if local {
                            self.injector.key(hid, down);
                        } else {
                            self.send(&dev, Msg::Key { hid, down });
                        }
                    };
                    if shift {
                        press(keymap::L_SHIFT, true);
                    }
                    press(hid, true);
                    press(hid, false);
                    if shift {
                        press(keymap::L_SHIFT, false);
                    }
                }
            }
            AgentOp::Ascii(on) => {
                if local {
                    if self.agent.ascii != on {
                        self.agent.ascii = on;
                        self.cfg.platform.ascii_input(on);
                    }
                } else if self.peer_version(&dev).is_some_and(|v| v >= VERSION_ASCII) {
                    self.send(&dev, Msg::AsciiInput { on });
                }
            }
            AgentOp::Motion { dx, dy } => {
                if local {
                    let displays = self.hub.usable_displays();
                    if self.injector.motion(&displays, dx, dy).is_some() {
                        self.injector.stay();
                    }
                } else {
                    self.send(&dev, Msg::Motion { dx, dy });
                }
            }
            AgentOp::Paste(text) => {
                if local {
                    if let Some(c) = &self.clip {
                        let _ = c.send(ClipReq::Paste { text, mac: self.me.os == "macos" });
                    }
                } else if self.peer_version(&dev).is_some_and(|v| v >= VERSION_AGENT) {
                    self.send(&dev, Msg::Paste { text });
                } else if agent::typeable(&text) {
                    for c in text.chars().filter(|c| *c != '\r') {
                        let Some((hid, shift)) = agent::char_hid(c) else { continue };
                        if shift {
                            self.send(&dev, Msg::Key { hid: keymap::L_SHIFT, down: true });
                        }
                        self.send(&dev, Msg::Key { hid, down: true });
                        self.send(&dev, Msg::Key { hid, down: false });
                        if shift {
                            self.send(&dev, Msg::Key { hid: keymap::L_SHIFT, down: false });
                        }
                    }
                } else {
                    return err("oldVersion", "that computer runs an older UltraLinking that can only type plain ASCII; update it to type other text");
                }
            }
        }
        json!({ "ok": true })
    }

    // —— 截屏 ——

    fn agent_shot(&mut self, dev: &str, display: Option<&str>, zoom: Option<[f64; 4]>, reply: Reply) {
        let begin = self.agent_begin(dev, display, "screenshot", json!({ "zoom": zoom }), Level::View, None);
        if begin["ok"] != true {
            let _ = reply.send(begin);
            return;
        }
        let dev = begin["id"].as_str().unwrap_or_default().to_string();
        let display = begin["display"].as_str().unwrap_or_default().to_string();
        let (sw, sh) = (begin["space"][0].as_f64().unwrap_or(1.0).max(1.0), begin["space"][1].as_f64().unwrap_or(1.0).max(1.0));
        let region = zoom.map(|z| [(z[0] / sw) as f32, (z[1] / sh) as f32, (z[2] / sw) as f32, (z[3] / sh) as f32]);
        let space = (sw as u32, sh as u32);
        let want = Want { max_w: agent::SHOT_MAX, max_h: agent::SHOT_MAX, fps: 2, region }.sane();
        if dev == self.me.id {
            if !self.cfg.screen.permitted(false) {
                let _ = reply.send(err("permission", "this computer has not allowed screen recording for UltraLinking"));
                return;
            }
            let Ok(d) = self.agent_display(&dev, Some(&display)) else { return };
            let (screen, ev, dir, name) = (self.cfg.screen.clone(), self.ev_tx.clone(), self.cfg.dir.clone(), self.name_of(&dev));
            std::thread::spawn(move || {
                let v = match screen.capture(&d, want.region, want.max_w, want.max_h) {
                    Ok(s) if s.w > 0 && s.h > 0 => {
                        let (w, h, px) = screen::fit(&s, want.max_w, want.max_h);
                        let jpeg = screen::encode_jpeg(&px, w, h, 80, s.bgra);
                        if want.region.is_none() {
                            let _ = ev.send(Ev::Cmd(Cmd::Agent(AgentCmd::Space { dev: dev.clone(), display: display.clone(), w, h }, None)));
                        }
                        shot_json(&dev, &display, w, h, if zoom.is_some() { space } else { (w, h) }, zoom, None, &jpeg)
                    }
                    Ok(_) => err("capture", "empty picture"),
                    Err(e) => err("capture", e),
                };
                let ok = v["ok"] == true;
                agent::log(&dir, json!({ "t": now_ms(), "act": "screenshot", "dev": dev, "name": name, "display": display, "detail": { "zoom": zoom }, "ok": ok, "error": if ok { Value::Null } else { v["error"].clone() } }));
                let _ = reply.send(v);
            });
            return;
        }
        match self.peer_version(&dev) {
            None => {
                let _ = reply.send(err("offline", format!("{} is offline", self.name_of(&dev))));
                return;
            }
            Some(v) if v < VERSION_WATCH => {
                let _ = reply.send(err("oldVersion", "update UltraLinking on that computer"));
                return;
            }
            _ => {}
        }
        let key = (dev.clone(), display.clone());
        if self.agent.shots.iter().any(|p| p.dev == dev && p.display == display) {
            let _ = reply.send(err("busy", "a screenshot of that screen is already being taken; try again"));
            return;
        }
        let prior = self.watching.get(&key).cloned();
        let mut want = want;
        let mut skip = None;
        if let Some(p) = &prior {
            if *p == want {
                // 一样的设置对方不会重发静止的画面：差一个像素，逼它出一帧新的
                want.max_w -= 1;
            }
            if p.max_w < want.max_w || p.max_h < want.max_h {
                skip = self.agent.last_dims.get(&key).filter(|d| d.2 == p.region).map(|d| (d.0, d.1));
            }
        }
        let region = want.region;
        self.watching.insert(key, want.clone());
        self.send(&dev, Msg::Watch { display: display.clone(), want });
        self.agent.shots.push(PendingShot { zoom, space, dev, display, region, prior, skip, seen: 0, retried: false, at: Instant::now(), reply });
    }

    /// 别的电脑发来一帧：是助手在等的就交给它。返回 true = 这一帧界面不要
    pub(super) fn agent_frame(&mut self, peer: &str, display: &str, f: &Frame) -> bool {
        let Some(i) = self.agent.shots.iter().position(|p| p.dev == peer && p.display == display) else {
            self.agent.last_dims.insert((peer.to_string(), display.to_string()), (f.w, f.h, f.region));
            return false;
        };
        let p = &mut self.agent.shots[i];
        p.seen += 1;
        let stale = f.region != p.region || (p.skip == Some((f.w, f.h)) && p.seen < 4);
        if stale {
            if p.prior.is_none() {
                self.send(peer, Msg::FrameAck { display: display.to_string() });
                return true;
            }
            return false;
        }
        // 桌面复制刚建好时偶尔给一张全黑的首帧：小得反常就再要一帧（只要一次）
        let p = &mut self.agent.shots[i];
        if !p.retried && (f.jpeg.len() as u64) * 40 < f.w as u64 * f.h as u64 {
            p.retried = true;
            p.skip = Some((f.w, f.h));
            p.seen = 0;
            let key = (peer.to_string(), display.to_string());
            if let Some(mut w) = self.watching.get(&key).cloned() {
                // 宽高都差一个像素：横屏竖屏出来的帧大小都会变，和黑帧分得开
                w.max_w = if w.max_w % 2 == 0 { w.max_w - 1 } else { w.max_w + 1 };
                w.max_h = if w.max_h % 2 == 0 { w.max_h - 1 } else { w.max_h + 1 };
                self.watching.insert(key, w.clone());
                self.send(peer, Msg::Watch { display: display.to_string(), want: w });
            }
            let consume = self.agent.shots[i].prior.is_none();
            if consume {
                self.send(peer, Msg::FrameAck { display: display.to_string() });
            }
            return consume;
        }
        let p = self.agent.shots.remove(i);
        let key = (p.dev.clone(), p.display.clone());
        agent::log(&self.cfg.dir, json!({ "t": now_ms(), "act": "screenshot", "dev": p.dev, "name": self.name_of(&p.dev), "display": p.display, "detail": { "zoom": p.zoom }, "ok": true }));
        if p.region.is_none() {
            self.agent.space.insert(key.clone(), (f.w, f.h));
        }
        let space = if p.zoom.is_some() { p.space } else { (f.w, f.h) };
        let v = shot_json(&p.dev, &p.display, f.w, f.h, space, p.zoom, f.cursor, &f.jpeg);
        let _ = p.reply.send(v);
        match p.prior {
            Some(w) => {
                self.watching.insert(key, w.clone());
                self.send(peer, Msg::Watch { display: display.to_string(), want: w });
                false
            }
            None => {
                self.watching.remove(&key);
                self.send(peer, Msg::Unwatch { display: display.to_string() });
                true
            }
        }
    }

    /// 截图没截成：「在看哪些屏」还原成截图之前的样子。不还原的话，那台重连后会一直给本机发没人看的画面，它的屏上也一直亮着「正被看」
    fn unwatch_shot(&mut self, p: &PendingShot) {
        let key = (p.dev.clone(), p.display.clone());
        match &p.prior {
            Some(w) => {
                self.watching.insert(key, w.clone());
            }
            None => {
                self.watching.remove(&key);
            }
        }
    }

    /// 对方拒绝看屏（没开协同、Mac 没给屏幕录制……）：在等的截图也失败
    pub(super) fn agent_watch_denied(&mut self, peer: &str, display: &str, reason: &str) -> bool {
        let mut hit = false;
        let mut i = 0;
        while i < self.agent.shots.len() {
            if self.agent.shots[i].dev == peer && self.agent.shots[i].display == display {
                let p = self.agent.shots.remove(i);
                let hint = match reason {
                    "collabOff" => "shared control is off on that computer",
                    "permission" => "that Mac has not allowed screen recording for UltraLinking; request_permission screenRecording asks the person there",
                    _ => "",
                };
                agent::log(&self.cfg.dir, json!({ "t": now_ms(), "act": "screenshot", "dev": peer, "name": self.name_of(peer), "ok": false, "error": reason }));
                hit = true;
                let gui = p.prior.is_some();
                self.unwatch_shot(&p);
                let _ = p.reply.send(err(reason, hint));
                if gui {
                    return false; // 界面那一路也要知道
                }
            } else {
                i += 1;
            }
        }
        hit
    }

    // —— 剪贴板 ——

    fn agent_clip_get(&mut self, dev: &str, reply: Reply) {
        let begin = self.agent_begin(dev, None, "clipboardRead", Value::Null, Level::Control, None);
        if begin["ok"] != true {
            let _ = reply.send(begin);
            return;
        }
        let dev = begin["id"].as_str().unwrap_or_default().to_string();
        if dev == self.me.id {
            if let Some(c) = &self.clip {
                let _ = c.send(ClipReq::Fetch { peer: String::new() });
            }
        } else if self.peer_version(&dev).is_some_and(|v| v >= VERSION_AGENT) {
            self.send(&dev, Msg::ClipboardGet);
        } else {
            let _ = reply.send(err("oldVersion", "update UltraLinking on that computer to read its clipboard"));
            return;
        }
        let key = if dev == self.me.id { String::new() } else { dev };
        self.agent.clip_waits.push((key, reply, Instant::now()));
    }

    /// 剪贴板读回来了（peer 为空 = 本机）
    pub(super) fn agent_clip_text(&mut self, peer: &str, text: String) {
        let mut i = 0;
        while i < self.agent.clip_waits.len() {
            if self.agent.clip_waits[i].0 == peer {
                let (_, r, _) = self.agent.clip_waits.remove(i);
                let _ = r.send(json!({ "ok": true, "text": text }));
            } else {
                i += 1;
            }
        }
    }

    fn agent_clip_set(&mut self, dev: &str, text: String) -> Value {
        let begin = self.agent_begin(dev, None, "clipboardWrite", json!({ "chars": text.chars().count() }), Level::Control, None);
        if begin["ok"] != true {
            return begin;
        }
        let dev = begin["id"].as_str().unwrap_or_default().to_string();
        if dev == self.me.id {
            if let Some(c) = &self.clip {
                let _ = c.send(ClipReq::Set(text));
            }
        } else {
            self.clip_known.insert(dev.clone(), text_hash(&text));
            self.send(&dev, Msg::Clipboard { text });
        }
        json!({ "ok": true })
    }

    // —— 被控方 ——

    /// 版本 5 的新消息
    pub(super) fn agent_msg(&mut self, peer: String, m: Msg) {
        match m {
            Msg::Agent { on } => {
                let was = self.agent.here.clone();
                self.agent.here = on.then(|| peer.clone()).or(if was.as_deref() == Some(&peer) { None } else { was.clone() });
                if self.agent.here != was {
                    self.agent_here_changed();
                }
            }
            Msg::AgentStop => self.agent_stopped(&format!("stop pressed on {}", self.name_of(&peer))),
            Msg::EnterHere => {
                let (x, y) = self.platform_cursor();
                self.accept_control(&peer, x, y);
            }
            Msg::Paste { text } => {
                if !self.collab || self.controlled_by.as_deref() != Some(&peer) {
                    return;
                }
                if let Some(c) = &self.clip {
                    self.clip_known.insert(peer, text_hash(&text));
                    let _ = c.send(ClipReq::Paste { text, mac: self.me.os == "macos" });
                }
            }
            Msg::ClipboardGet => {
                if !self.collab {
                    self.send(&peer, Msg::ClipboardText { text: String::new() });
                    return;
                }
                if let Some(c) = &self.clip {
                    let _ = c.send(ClipReq::Fetch { peer });
                }
            }
            Msg::ClipboardText { text } => self.agent_clip_text(&peer, text),
            Msg::AsciiInput { on } => {
                let mine = self.collab && self.controlled_by.as_deref() == Some(&peer);
                if (mine || !on) && self.agent.ascii != on {
                    self.agent.ascii = on;
                    self.cfg.platform.ascii_input(on);
                }
            }
            _ => {}
        }
    }

    fn platform_cursor(&self) -> (i32, i32) {
        self.cfg.platform.cursor()
    }

    fn agent_here_changed(&mut self) {
        let by = self.agent.here.as_ref().map(|p| self.name_of(p));
        if by.is_none() && self.agent.ascii {
            // AI 走了，输入法还没切回：切回去
            self.agent.ascii = false;
            self.cfg.platform.ascii_input(false);
        }
        if by.is_some() {
            self.hub.set_esc_watch(true);
        } else if self.view_ctl.is_none() && self.view_armed.is_none() && self.agent.ctl.is_none() {
            self.hub.set_esc_watch(false);
        }
        self.notify(Notice::AgentHere { by });
    }

    /// 急停（本机按了 Ctrl+Alt+Esc，或被操作的那台按了）：「操作」授权全部降为「只看」
    pub(super) fn agent_stopped(&mut self, why: &str) {
        let active = self.agent.ctl.is_some();
        self.agent_release();
        if self.agent.access.stop() || active {
            self.agent.access.save(&self.cfg.dir);
            agent::log(&self.cfg.dir, json!({ "t": now_ms(), "act": "emergencyStop", "detail": why }));
            self.notify(Notice::AgentStopped);
            self.publish_agent();
        }
    }

    /// 本机按了急停
    pub(super) fn agent_escape(&mut self) {
        // 本机正被别的电脑上的 AI 操作：告诉那台收回授权
        if let Some(p) = self.agent.here.take() {
            self.send(&p, Msg::AgentStop);
            if self.controlled_by.as_deref() == Some(&p) {
                self.injector.release_all();
                self.set_controlled(None, "agentEscape");
                self.notify(Notice::ControlledBy { dev: None, name: None });
            }
            self.agent_here_changed();
        }
        if self.agent.ctl.is_some() || self.agent.access.all == Level::Control || self.agent.access.devices.values().any(|l| *l == Level::Control) {
            self.agent_stopped("stop pressed on this computer");
        }
    }

    pub(super) fn agent_lost_peer(&mut self, peer: &str) {
        if self.agent.ctl.as_ref().is_some_and(|(d, _)| d == peer) {
            self.agent.ctl = None;
            self.notify(Notice::AgentDriving { dev: None, name: None, local: false });
        }
        if self.agent.here.as_deref() == Some(peer) {
            self.agent.here = None;
            self.agent_here_changed();
        }
        let mut i = 0;
        while i < self.agent.shots.len() {
            if self.agent.shots[i].dev == peer {
                let p = self.agent.shots.remove(i);
                self.unwatch_shot(&p);
                let _ = p.reply.send(err("offline", "the computer went offline"));
            } else {
                i += 1;
            }
        }
    }

    /// 被控方拒绝了（没开协同、被别人接管）：助手的操作也就结束了
    pub(super) fn agent_rejected(&mut self, peer: &str) {
        if self.agent.ctl.as_ref().is_some_and(|(d, _)| d == peer) {
            self.agent.ctl = None;
            if self.view_ctl.is_none() && self.view_armed.is_none() {
                self.hub.set_esc_watch(false);
            }
            self.notify(Notice::AgentDriving { dev: None, name: None, local: false });
        }
    }

    pub(super) fn agent_tick(&mut self) {
        let now = Instant::now();
        if self.agent.ctl.as_ref().is_some_and(|(_, t)| now.duration_since(*t) > Duration::from_secs(agent::IDLE_SECS)) {
            self.agent_release();
        }
        // 到期的授权
        if self.agent.access.until_ms.is_some() && self.agent.access.expired(now_ms()) {
            self.agent.access = Access::default();
            self.agent.access.save(&self.cfg.dir);
            self.agent_release();
            agent::log(&self.cfg.dir, json!({ "t": now_ms(), "act": "expired" }));
            self.publish_agent();
        }
        let mut i = 0;
        while i < self.agent.shots.len() {
            if now.duration_since(self.agent.shots[i].at) > SHOT_TIMEOUT {
                let p = self.agent.shots.remove(i);
                let key = (p.dev.clone(), p.display.clone());
                match p.prior {
                    Some(w) => {
                        self.watching.insert(key, w.clone());
                        self.send(&p.dev, Msg::Watch { display: p.display.clone(), want: w });
                    }
                    None => {
                        self.watching.remove(&key);
                        self.send(&p.dev, Msg::Unwatch { display: p.display.clone() });
                    }
                }
                agent::log(&self.cfg.dir, json!({ "t": now_ms(), "act": "screenshot", "dev": p.dev, "name": self.name_of(&p.dev), "ok": false, "error": "timeout" }));
                let _ = p.reply.send(err("timeout", "no picture arrived; is the computer awake and is shared control on there?"));
            } else {
                i += 1;
            }
        }
        let mut i = 0;
        while i < self.agent.clip_waits.len() {
            if now.duration_since(self.agent.clip_waits[i].2) > CLIP_TIMEOUT {
                let (_, r, _) = self.agent.clip_waits.remove(i);
                let _ = r.send(err("timeout", "no answer"));
            } else {
                i += 1;
            }
        }
    }
}

/// space：助手点按用的坐标空间（整屏截图的大小）；zoom 截图时和图片大小不同
#[allow(clippy::too_many_arguments)]
fn shot_json(dev: &str, display: &str, w: u32, h: u32, space: (u32, u32), region: Option<[f64; 4]>, cursor: Option<[f32; 2]>, jpeg: &[u8]) -> Value {
    json!({
        "ok": true,
        "id": dev,
        "display": display,
        "width": w,
        "height": h,
        "space": [space.0, space.1],
        "zoom": region,
        "cursor": cursor,
        "mime": "image/jpeg",
        "data": agent::base64(jpeg),
    })
}
