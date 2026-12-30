//! 换电脑的三件小事：热键直达某台电脑、防屏边误切、找光标。
//!
//! 设置都在共用偏好（prefs.json，所有电脑同步）里，键名：
//! - `switchKeys`：热键用哪组修饰键，"ctrlAlt"（默认，Mac 上是 Control+Option）/ "ctrlShift" / "altShift" / "off"。
//!   修饰键 + 1..9 直达第几台，修饰键 + L 锁住 / 放开光标。
//! - `switchNums`：{"电脑 id": 1..9} 自己指定的编号；没指定的按排列从左到右补上空着的号。
//! - `edgeMode`："instant"（默认，推到边上就过）/ "dwell"（在边上停一下才过）/ "double"（连推两下才过）。
//! - `edgeDelay`：停多久（毫秒，默认 300）。
//! - `edgeCorners`：四角防误切（默认开）：碰一下屏角不走，手一直往外推 [`CORNER_HOLD`] 才算真要过去。
//! - `findCursor`：连按两下 Ctrl 找光标（默认开）。

use crate::geometry::{Display, Side};
use std::time::{Duration, Instant};

/// 修饰键位：1 Ctrl、2 Alt（Mac Option）、4 Shift、8 Win/⌘
pub const M_CTRL: u8 = 1;
pub const M_ALT: u8 = 2;
pub const M_SHIFT: u8 = 4;
pub const M_GUI: u8 = 8;

/// 连推两下：第二下要在第一下之后这么久之内
pub const DOUBLE_MS: u64 = 500;
/// 四角：离屏角这么多逻辑点以内，要一直往外推才切
pub const CORNER_PT: f64 = 24.0;
/// 在屏角上连续往外推这么久就放行。只挡不放的话，从旁边过来、落点在角里的光标会困在那边（12-26 真机）
pub const CORNER_HOLD: Duration = Duration::from_millis(150);
/// 两下外推隔得比这久就不算连续（停在角上点开始菜单时手抖的那几下攒不起来）
const FIRM_GAP: Duration = Duration::from_millis(200);
/// 刚从一条边进来（或者画面卡了一下、光标一下子跳到了边上）之后这么久之内，这条边要连续推 [`WARY_HOLD`] 才出去：
/// 网络卡一下时手和眼对不上，擦到边就走会在两台之间来回弹（12-30 真机：33 秒进出 Mac 8 次，最快 4 毫秒又回去）
const WARY: Duration = Duration::from_millis(400);
const WARY_HOLD: Duration = Duration::from_millis(100);
/// 光标离开边这么远（原生单位）才算「从边上退回来了」
const AWAY_PX: i32 = 3;
/// 两下 Ctrl：每一下按住不超过这么久，两下之间不超过这么久
const TAP_MS: u64 = 300;
const TAP_GAP_MS: u64 = 400;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EdgeMode {
    Instant,
    /// 在边上停这么多毫秒
    Dwell(u64),
    Double,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchCfg {
    /// 热键的修饰键（0 = 关）
    pub mods: u8,
    pub edge: EdgeMode,
    pub corners: bool,
    pub find: bool,
}

impl Default for SwitchCfg {
    fn default() -> Self {
        SwitchCfg { mods: M_CTRL | M_ALT, edge: EdgeMode::Instant, corners: true, find: true }
    }
}

impl SwitchCfg {
    pub fn from_prefs(p: &serde_json::Value) -> SwitchCfg {
        let d = SwitchCfg::default();
        let mods = match p.get("switchKeys").and_then(|v| v.as_str()) {
            Some("off") => 0,
            Some("ctrlShift") => M_CTRL | M_SHIFT,
            Some("altShift") => M_ALT | M_SHIFT,
            _ => d.mods,
        };
        let delay = p.get("edgeDelay").and_then(|v| v.as_u64()).unwrap_or(300).clamp(100, 2000);
        let edge = match p.get("edgeMode").and_then(|v| v.as_str()) {
            Some("dwell") => EdgeMode::Dwell(delay),
            Some("double") => EdgeMode::Double,
            _ => EdgeMode::Instant,
        };
        SwitchCfg {
            mods,
            edge,
            corners: p.get("edgeCorners").and_then(|v| v.as_bool()).unwrap_or(d.corners),
            find: p.get("findCursor").and_then(|v| v.as_bool()).unwrap_or(d.find),
        }
    }
}

/// 推到边上这一下该怎么办
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    Go,
    /// 还要在边上停这么久
    Wait(Duration),
    /// 不过：7 四角、8 等第二下、9 锁住了、11 刚过来，再推一下（数字同 input::edge_reason）
    Hold(u8),
}

#[derive(Debug, Clone)]
struct Touch {
    display: String,
    side: Side,
    /// 边所在的那一行/列
    at: i32,
    t: Instant,
}

/// 防误切：记住光标什么时候顶到哪条边、上一次顶边是什么时候。
/// 本机光标（Hub）和别的电脑交过来的光标（被控方的 Injector）各用一个
#[derive(Debug, Default)]
pub struct EdgeGate {
    /// 光标正顶在这条边上（从什么时候起）
    on: Option<Touch>,
    /// 上一次「顶上去」（连推两下用）
    tap: Option<Touch>,
    /// 正在要「推稳了」才放行的地方往外推：从什么时候起、最近一下是什么时候
    firm: Option<(Touch, Instant)>,
    /// 这条边要小心：刚从它进来，或者光标刚跳到它上面
    wary: Option<Touch>,
}

fn edge_coord(side: Side, x: i32, y: i32) -> i32 {
    match side {
        Side::Left | Side::Right => x,
        Side::Top | Side::Bottom => y,
    }
}

/// (x, y) 在这条边上离屏角近不近
pub fn in_corner(d: &Display, side: Side, x: i32, y: i32) -> bool {
    let r = (CORNER_PT * d.scale.max(0.1)).round() as i32;
    let (along, lo, hi) = match side {
        Side::Left | Side::Right => (y, d.y, d.y + d.height as i32 - 1),
        Side::Top | Side::Bottom => (x, d.x, d.x + d.width as i32 - 1),
    };
    // 屏太小（比两个角加起来还窄）就不挡，不然整条边都过不去
    if hi - lo < 4 * r {
        return false;
    }
    along - lo < r || hi - along < r
}

impl EdgeGate {
    /// 光标往 display 的 side 边外推（已经确认这条边通往别处）
    pub fn push(&mut self, cfg: &SwitchCfg, d: &Display, side: Side, x: i32, y: i32, now: Instant) -> Verdict {
        let touch = Touch { display: d.id.clone(), side, at: edge_coord(side, x, y), t: now };
        let hold = if cfg.corners && in_corner(d, side, x, y) {
            CORNER_HOLD
        } else if self.wary.as_ref().is_some_and(|w| w.display == touch.display && w.side == side && now.saturating_duration_since(w.t) < WARY) {
            WARY_HOLD
        } else {
            Duration::ZERO
        };
        if !hold.is_zero() {
            let since = match &self.firm {
                Some((t, last)) if t.display == touch.display && t.side == side && now.saturating_duration_since(*last) <= FIRM_GAP => t.t,
                _ => now,
            };
            self.firm = Some((Touch { t: since, ..touch.clone() }, now));
            if now.saturating_duration_since(since) < hold {
                // 碰一下不算一下（免得在角上点开始菜单时攒出「第一下」）
                self.on = None;
                return Verdict::Hold(if hold == CORNER_HOLD { 7 } else { 11 });
            }
        } else {
            self.firm = None;
        }
        let same = |t: &Touch| t.display == touch.display && t.side == touch.side;
        match cfg.edge {
            EdgeMode::Instant => {
                self.reset();
                Verdict::Go
            }
            EdgeMode::Dwell(ms) => {
                let since = match &self.on {
                    Some(t) if same(t) => t.t,
                    _ => {
                        self.on = Some(touch);
                        now
                    }
                };
                let need = Duration::from_millis(ms);
                let had = now.saturating_duration_since(since);
                if had >= need {
                    self.reset();
                    Verdict::Go
                } else {
                    Verdict::Wait(need - had)
                }
            }
            EdgeMode::Double => {
                if self.on.as_ref().is_some_and(same) {
                    // 一直顶着不算第二下；第二下从最后一次碰边算起
                    if let Some(t) = self.tap.as_mut().filter(|t| t.display == touch.display && t.side == touch.side) {
                        t.t = now;
                    }
                    return Verdict::Hold(8);
                }
                let again = self.tap.as_ref().is_some_and(|t| same(t) && now.saturating_duration_since(t.t) <= Duration::from_millis(DOUBLE_MS));
                if again {
                    self.reset();
                    return Verdict::Go;
                }
                self.on = Some(touch.clone());
                self.tap = Some(touch);
                Verdict::Hold(8)
            }
        }
    }

    /// 光标动了但没往边外推：往屏里退回几个像素才算离开了那条边（越过边的坐标不算）
    pub fn moved(&mut self, x: i32, y: i32) {
        let away = |t: &Touch| {
            let c = edge_coord(t.side, x, y);
            let inward = match t.side {
                Side::Left | Side::Top => c - t.at,
                Side::Right | Side::Bottom => t.at - c,
            };
            inward >= AWAY_PX
        };
        if self.on.as_ref().is_some_and(away) {
            self.on = None;
        }
        if self.firm.as_ref().is_some_and(|(t, _)| away(t)) {
            self.firm = None;
        }
    }

    /// 停够了吗（等的那块屏、那条边；还要调用方确认光标仍在边上）
    pub fn due(&self, cfg: &SwitchCfg, now: Instant) -> Option<(String, Side)> {
        let EdgeMode::Dwell(ms) = cfg.edge else { return None };
        let t = self.on.as_ref()?;
        (now.saturating_duration_since(t.t) >= Duration::from_millis(ms)).then(|| (t.display.clone(), t.side))
    }

    pub fn waiting(&self) -> bool {
        self.on.is_some() || self.firm.is_some()
    }

    pub fn reset(&mut self) {
        self.on = None;
        self.tap = None;
        self.firm = None;
        self.wary = None;
    }

    /// 光标落到了 (x, y)：刚从别的电脑过来，或者一下子跳到了这里。贴着哪条边，那条边就先小心一阵
    pub fn landed(&mut self, d: &Display, x: i32, y: i32, now: Instant) {
        let (r, b) = (d.x + d.width as i32 - 1, d.y + d.height as i32 - 1);
        let near = [(Side::Left, x - d.x), (Side::Right, r - x), (Side::Top, y - d.y), (Side::Bottom, b - y)];
        self.wary = near.into_iter().filter(|(_, n)| *n <= AWAY_PX).min_by_key(|(_, n)| *n).map(|(side, _)| Touch { display: d.id.clone(), side, at: edge_coord(side, x, y), t: now });
    }
}

/// 认「连按两下 Ctrl」：每一下按下又松开、中间没按别的键
#[derive(Debug, Default)]
pub struct DoubleTap {
    down_at: Option<Instant>,
    /// 上一下完整的点按（松开的时刻）
    last: Option<Instant>,
}

impl DoubleTap {
    /// 每个按键事件都喂进来。返回 true = 刚好是第二下松开
    pub fn key(&mut self, is_ctrl: bool, down: bool, others_held: bool, now: Instant) -> bool {
        if !is_ctrl {
            if down {
                *self = DoubleTap::default();
            }
            return false;
        }
        if down {
            if others_held {
                *self = DoubleTap::default();
            } else if self.down_at.is_none() {
                self.down_at = Some(now);
            }
            return false;
        }
        let Some(d) = self.down_at.take() else { return false };
        if now.saturating_duration_since(d) > Duration::from_millis(TAP_MS) {
            self.last = None;
            return false;
        }
        if self.last.is_some_and(|l| now.saturating_duration_since(l) <= Duration::from_millis(TAP_GAP_MS + TAP_MS)) {
            self.last = None;
            return true;
        }
        self.last = Some(now);
        false
    }

    /// 鼠标点击也打断
    pub fn clear(&mut self) {
        *self = DoubleTap::default();
    }
}

/// 热键编号：自己指定的先占号，其余按排列里从左到右（同列从上到下）补空着的号，最多 9 台。
/// devs：(id, 在排列里最左的 x, 最上的 y)；不在排列里的电脑给 None，排在最后（按传进来的顺序）
pub fn numbering(devs: &[(String, Option<(i64, i64)>)], fixed: &serde_json::Value) -> Vec<(u8, String)> {
    let mut out: Vec<(u8, String)> = Vec::new();
    let mut used = [false; 10];
    for (id, _) in devs {
        if let Some(n) = fixed.get(id).and_then(|v| v.as_u64()).filter(|n| (1..=9).contains(n)) {
            if !used[n as usize] {
                used[n as usize] = true;
                out.push((n as u8, id.clone()));
            }
        }
    }
    let mut rest: Vec<(usize, &String, Option<(i64, i64)>)> =
        devs.iter().enumerate().filter(|(_, (id, _))| !out.iter().any(|(_, o)| o == id)).map(|(i, (id, p))| (i, id, *p)).collect();
    rest.sort_by_key(|(i, _, p)| match p {
        Some((x, y)) => (0, *x, *y, *i),
        None => (1, 0, 0, *i),
    });
    let mut next = 1usize;
    for (_, id, _) in rest {
        // 自己指定成 0（= 不要编号）的跳过
        if fixed.get(id.as_str()).and_then(|v| v.as_u64()) == Some(0) {
            continue;
        }
        while next <= 9 && used[next] {
            next += 1;
        }
        if next > 9 {
            break;
        }
        used[next] = true;
        out.push((next as u8, id.clone()));
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disp() -> Display {
        Display { id: "a".into(), name: "a".into(), width: 1920, height: 1080, x: 0, y: 0, physical_mm: [0, 0], scale: 1.0 }
    }

    #[test]
    fn corners_hold() {
        let d = disp();
        let mut g = EdgeGate::default();
        let c = SwitchCfg::default();
        let t = Instant::now();
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 5, t), Verdict::Hold(7));
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 1075, t), Verdict::Hold(7));
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 500, t), Verdict::Go);
        let off = SwitchCfg { corners: false, ..c };
        assert_eq!(g.push(&off, &d, Side::Right, 1919, 5, t), Verdict::Go);
    }

    #[test]
    fn steady_push_goes_through_a_corner() {
        let d = disp();
        let c = SwitchCfg::default();
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut push = |g: &mut EdgeGate, at| g.push(&c, &d, Side::Right, 1919, 5, ms(at));
        let mut g = EdgeGate::default();
        for at in (0..150).step_by(8) {
            assert_eq!(push(&mut g, at), Verdict::Hold(7), "{at}");
        }
        assert_eq!(push(&mut g, 152), Verdict::Go);
        // 隔久了的几下不连着算
        let mut g = EdgeGate::default();
        for at in [0, 250, 500, 750] {
            assert_eq!(push(&mut g, at), Verdict::Hold(7), "{at}");
        }
        // 中间退回来过：重新算
        let mut g = EdgeGate::default();
        push(&mut g, 0);
        push(&mut g, 100);
        assert!(g.waiting());
        g.moved(1910, 5);
        assert!(!g.waiting());
        assert_eq!(push(&mut g, 190), Verdict::Hold(7));
    }

    #[test]
    fn the_edge_just_crossed_needs_a_firm_push() {
        let d = disp();
        let c = SwitchCfg::default();
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut g = EdgeGate::default();
        g.landed(&d, 0, 500, t);
        assert_eq!(g.push(&c, &d, Side::Left, 0, 500, ms(4)), Verdict::Hold(11), "擦一下不回去");
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 500, ms(8)), Verdict::Go, "别的边照常");
        g.landed(&d, 0, 500, t);
        for at in (4..100).step_by(8) {
            assert_eq!(g.push(&c, &d, Side::Left, 0, 500, ms(at)), Verdict::Hold(11), "{at}");
        }
        assert_eq!(g.push(&c, &d, Side::Left, 0, 500, ms(108)), Verdict::Go, "真想回去");
        // 过了一阵就和平时一样，落在屏中间的也不用小心
        g.landed(&d, 0, 500, t);
        assert_eq!(g.push(&c, &d, Side::Left, 0, 500, ms(410)), Verdict::Go);
        g.landed(&d, 900, 500, t);
        assert_eq!(g.push(&c, &d, Side::Left, 0, 500, ms(100)), Verdict::Go);
    }

    #[test]
    fn dwell_needs_time_on_the_edge() {
        let d = disp();
        let mut g = EdgeGate::default();
        let c = SwitchCfg { edge: EdgeMode::Dwell(300), ..Default::default() };
        let t = Instant::now();
        assert!(matches!(g.push(&c, &d, Side::Right, 1919, 500, t), Verdict::Wait(_)));
        assert!(matches!(g.push(&c, &d, Side::Right, 1919, 510, t + Duration::from_millis(100)), Verdict::Wait(_)));
        assert_eq!(g.due(&c, t + Duration::from_millis(200)), None);
        assert_eq!(g.due(&c, t + Duration::from_millis(310)), Some(("a".into(), Side::Right)));
        // 退回来就重新计时
        g.moved(1910, 500);
        assert!(!g.waiting());
        assert!(matches!(g.push(&c, &d, Side::Right, 1919, 500, t + Duration::from_millis(320)), Verdict::Wait(_)));
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 500, t + Duration::from_millis(700)), Verdict::Go);
    }

    #[test]
    fn double_push() {
        let d = disp();
        let mut g = EdgeGate::default();
        let c = SwitchCfg { edge: EdgeMode::Double, ..Default::default() };
        let t = Instant::now();
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 500, t), Verdict::Hold(8));
        // 一直顶着不算
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 500, t + Duration::from_millis(100)), Verdict::Hold(8));
        // 沿着边滑不算退回
        g.moved(1919, 600);
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 600, t + Duration::from_millis(150)), Verdict::Hold(8));
        g.moved(1900, 600);
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 600, t + Duration::from_millis(300)), Verdict::Go);
        // 越过边的坐标（Windows 钩子里常见）不算退回来
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 600, t + Duration::from_millis(1000)), Verdict::Hold(8));
        g.moved(1925, 600);
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 600, t + Duration::from_millis(1050)), Verdict::Hold(8));
        // 一直顶了很久，退回来马上再推：从最后一次碰边算，仍算两下
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 600, t + Duration::from_millis(1700)), Verdict::Hold(8));
        g.moved(1900, 600);
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 600, t + Duration::from_millis(1900)), Verdict::Go);
        // 两下隔太久不算
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 500, t + Duration::from_secs(2)), Verdict::Hold(8));
        g.moved(1900, 500);
        assert_eq!(g.push(&c, &d, Side::Right, 1919, 500, t + Duration::from_secs(3)), Verdict::Hold(8));
    }

    #[test]
    fn double_ctrl() {
        let mut k = DoubleTap::default();
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        assert!(!k.key(true, true, false, ms(0)));
        assert!(!k.key(true, false, false, ms(80)));
        assert!(!k.key(true, true, false, ms(200)));
        assert!(k.key(true, false, false, ms(260)));
        // Ctrl+C 中间按了别的键：不算
        assert!(!k.key(true, true, false, ms(1000)));
        assert!(!k.key(false, true, true, ms(1050)));
        assert!(!k.key(true, false, false, ms(1100)));
        assert!(!k.key(true, true, false, ms(1200)));
        assert!(!k.key(true, false, false, ms(1250)));
        // 按住太久不算
        assert!(!k.key(true, true, false, ms(3000)));
        assert!(!k.key(true, false, false, ms(3900)));
        assert!(!k.key(true, true, false, ms(4000)));
        assert!(!k.key(true, false, false, ms(4050)));
    }

    #[test]
    fn numbers_left_to_right_with_overrides() {
        let devs = vec![
            ("mac".to_string(), Some((2000, 0))),
            ("lex".to_string(), Some((0, 0))),
            ("td".to_string(), Some((-1920, 100))),
            ("new".to_string(), None),
        ];
        let n = numbering(&devs, &serde_json::json!({}));
        assert_eq!(n, vec![(1, "td".into()), (2, "lex".into()), (3, "mac".into()), (4, "new".into())]);
        let n = numbering(&devs, &serde_json::json!({ "mac": 1, "new": 0 }));
        assert_eq!(n, vec![(1, "mac".into()), (2, "td".into()), (3, "lex".into())]);
    }

    #[test]
    fn prefs() {
        let c = SwitchCfg::from_prefs(&serde_json::json!({ "switchKeys": "off", "edgeMode": "dwell", "edgeDelay": 50, "edgeCorners": false }));
        assert_eq!(c, SwitchCfg { mods: 0, edge: EdgeMode::Dwell(100), corners: false, find: true });
        assert_eq!(SwitchCfg::from_prefs(&serde_json::json!({})), SwitchCfg::default());
    }
}
