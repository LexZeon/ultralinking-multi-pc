//! 排列的几何：每块显示器在排列里的位置、哪些屏边贴着别的电脑、光标从哪条边出去落到哪里。
//! 和面板里 layout.js 的规则一致：两块屏边贴边且共享的长度 > 0 就算挨着；用户可以把某条连接断开。

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Display {
    pub id: String,
    pub name: String,
    /// 原生单位：Windows 是物理像素，macOS 是点
    pub width: u32,
    pub height: u32,
    /// 在这台电脑系统设置里的位置（主屏左上角为原点，y 向下）
    pub x: i32,
    pub y: i32,
    #[serde(rename = "physicalMm")]
    pub physical_mm: [u32; 2],
    /// 一个「逻辑点」等于多少原生单位。Windows 为 DPI/96，macOS 为 1。
    /// 鼠标位移按逻辑点传，跨电脑时手感一致。
    #[serde(default = "one")]
    pub scale: f64,
}

fn one() -> f64 {
    1.0
}

impl Display {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width as i32 && y < self.y + self.height as i32
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub os: String,
    pub displays: Vec<Display>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

/// 排列里的一块屏
#[derive(Clone, Debug)]
pub struct Rect {
    pub dev: String,
    pub display: String,
    /// 排列坐标
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
    /// 这块屏在它自己电脑系统坐标里的位置和大小（原生单位）。
    /// 排列 v3 里屏按实际物理大小摆放，和原生单位不再一比一，交接时按比例换算。
    pub nx: i64,
    pub ny: i64,
    pub nw: i64,
    pub nh: i64,
    /// 用户标了「这块屏现在给别的电脑用」（比如显示器切到了另一台电脑的输入）：
    /// 它还占着排列里的位置，但不和任何屏相通，光标也不会进去
    pub away: bool,
    /// 确知这块屏此刻在显示它这台电脑（读到的输入源、或用户指定给这台）。同一块显示器叠着几份时，光标交给这份
    pub shows: bool,
    /// 显示器关着 / 待机 / 没信号：像拔掉了一样，光标穿过它接到同一方向紧挨着的下一块（见 [`World::routes`]）
    pub dark: bool,
}

/// 排列 v3 的单位：1 = 0.25 毫米。数值大小和像素差不多，面板的缩放手感不变。
pub const UNITS_PER_MM: f64 = 4.0;

/// 一块屏按实际物理大小在排列里占多大（v3 单位）。系统报的物理尺寸不可信时（0、比例对不上），
/// 按「1 逻辑点 ≈ 0.25 毫米」估计。高度一律按像素比例算，避免物理尺寸取整带来的变形。
pub fn base_size(d: &Display) -> (i64, i64) {
    let (mut pw, mut ph) = (d.physical_mm[0] as f64, d.physical_mm[1] as f64);
    let ar = d.height.max(1) as f64 / d.width.max(1) as f64;
    // 竖着用的屏：有的系统按显示器面板（横的）报毫米数。像素是竖的、毫米是横的就对调，别当成不可信
    if (ph > pw) != (ar > 1.0) && pw != ph {
        std::mem::swap(&mut pw, &mut ph);
    }
    let trusted = pw >= 80.0 && ph >= 40.0 && ((ph / pw) / ar - 1.0).abs() < 0.15;
    let w = if trusted { pw * UNITS_PER_MM } else { d.width as f64 / d.scale.max(0.1) };
    (w.round().max(1.0) as i64, (w * ar).round().max(1.0) as i64)
}

/// 一台电脑的几块屏按实际大小的默认摆法（第一块屏左上角为原点）。
/// 系统设置里谁挨着谁、贴哪条边保持不变，沿边的错位按比例换算；和面板 layout.js 的 deviceRects 一致。
pub fn device_rects(ds: &[Display]) -> Vec<(i64, i64, i64, i64)> {
    let mut out: Vec<Option<(i64, i64, i64, i64)>> = vec![None; ds.len()];
    if ds.is_empty() {
        return vec![];
    }
    let (w0, h0) = base_size(&ds[0]);
    out[0] = Some((0, 0, w0, h0));
    for _ in 1..ds.len() {
        // 找一块还没摆、和已摆的某块在系统里最近的屏
        let mut best: Option<(i64, usize, usize)> = None;
        for (j, d) in ds.iter().enumerate().filter(|(j, _)| out[*j].is_none()) {
            for (i, p) in ds.iter().enumerate().filter(|(i, _)| out[*i].is_some()) {
                let gx = (p.x - (d.x + d.width as i32)).max(d.x - (p.x + p.width as i32)).max(0) as i64;
                let gy = (p.y - (d.y + d.height as i32)).max(d.y - (p.y + p.height as i32)).max(0) as i64;
                let g = gx * gx + gy * gy;
                if best.is_none_or(|b| g < b.0) {
                    best = Some((g, j, i));
                }
            }
        }
        let (_, j, i) = best.unwrap();
        let (d, p) = (&ds[j], &ds[i]);
        let (px, py, pw, ph) = out[i].unwrap();
        let (w, h) = base_size(d);
        let kx = pw as f64 / p.width.max(1) as f64;
        let ky = ph as f64 / p.height.max(1) as f64;
        // 在系统里 d 在 p 的哪一边：看哪个方向分得更开
        let dx = if d.x >= p.x + p.width as i32 { d.x - (p.x + p.width as i32) } else if d.x + d.width as i32 <= p.x { p.x - (d.x + d.width as i32) } else { -1 };
        let dy = if d.y >= p.y + p.height as i32 { d.y - (p.y + p.height as i32) } else if d.y + d.height as i32 <= p.y { p.y - (d.y + d.height as i32) } else { -1 };
        let along_x = px + ((d.x - p.x) as f64 * kx).round() as i64;
        let along_y = py + ((d.y - p.y) as f64 * ky).round() as i64;
        let r = if dx >= dy {
            if d.x >= p.x { (px + pw, along_y, w, h) } else { (px - w, along_y, w, h) }
        } else if d.y >= p.y {
            (along_x, py + ph, w, h)
        } else {
            (along_x, py - h, w, h)
        };
        out[j] = Some(r);
    }
    out.into_iter().map(|r| r.unwrap()).collect()
}

impl Rect {
    fn key(&self) -> String {
        format!("{}/{}", self.dev, self.display)
    }

    /// 排列坐标里沿 side 这条边方向的位置 → 本机系统坐标
    fn to_native(&self, side: Side, world: i64, end: bool) -> i32 {
        let (o, len, no, nlen) = match side {
            Side::Left | Side::Right => (self.y, self.h, self.ny, self.nh),
            Side::Top | Side::Bottom => (self.x, self.w, self.nx, self.nw),
        };
        let v = (world - o) as f64 * nlen as f64 / len.max(1) as f64;
        (no + if end { v.ceil() } else { v.floor() } as i64) as i32
    }

    /// 区间边界换算：第一个映射到 world 或之后的像素（和 to_world 的取像素中心一致）
    fn zone_bound(&self, side: Side, world: i64) -> i32 {
        let (o, len, no, nlen) = match side {
            Side::Left | Side::Right => (self.y, self.h, self.ny, self.nh),
            Side::Top | Side::Bottom => (self.x, self.w, self.nx, self.nw),
        };
        (no + ((world - o) as f64 * nlen as f64 / len.max(1) as f64 - 0.5).ceil() as i64) as i32
    }

    /// 本机系统坐标 → 排列坐标（沿边方向）
    fn to_world(&self, side: Side, native: i64) -> i64 {
        let (o, len, no, nlen) = match side {
            Side::Left | Side::Right => (self.y, self.h, self.ny, self.nh),
            Side::Top | Side::Bottom => (self.x, self.w, self.nx, self.nw),
        };
        // 取像素中心，避免缩小时两块屏的接缝处落到对方的区间外
        o + (((native - no) as f64 + 0.5) * len as f64 / nlen.max(1) as f64).floor() as i64
    }

    /// 这条边所在的行/列（系统坐标，最外侧像素）
    fn edge(&self, side: Side) -> i32 {
        (match side {
            Side::Right => self.nx + self.nw - 1,
            Side::Left => self.nx,
            Side::Bottom => self.ny + self.nh - 1,
            Side::Top => self.ny,
        }) as i32
    }
}

/// 本机某块屏的一段边，光标从这里推出去会到另一台电脑
#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    pub display: String,
    pub side: Side,
    /// 本机系统坐标里，这段边的起止（沿边方向，含 from 不含 to）
    pub from: i32,
    pub to: i32,
    /// 边所在的那一行/列（本机系统坐标，最外侧像素）
    pub at: i32,
    pub target_dev: String,
    /// 中间暂时跳过的电脑（锁屏、睡眠、离线…）：像拔掉一块显示器那样，两边临时接上。直接挨着时为空
    pub via: Vec<String>,
}

/// 光标落点：哪台电脑的哪块屏，那台电脑系统坐标里的位置
#[derive(Clone, Debug, PartialEq)]
pub struct Landing {
    pub dev: String,
    pub display: String,
    pub x: i32,
    pub y: i32,
}

/// 排列里标成「给别的电脑用」的屏（"电脑/屏"）
pub fn away_list(layout: &serde_json::Value) -> Vec<String> {
    layout.get("away").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default()
}

/// 本机哪些屏标成了「给别的电脑用」（屏 id）
pub fn away_displays(layout: &serde_json::Value, dev: &str) -> HashSet<String> {
    let prefix = format!("{dev}/");
    away_list(layout).into_iter().filter_map(|k| k.strip_prefix(&prefix).map(String::from)).collect()
}

/// 两块屏是不是同一型号的显示器（按型号名，和面板 main.js 的 sameMonitor 一致）。
/// 内建屏、「Display 1」这类通用名不算
pub fn same_monitor(a: &str, b: &str) -> bool {
    let key = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    let (x, y) = (key(a), key(b));
    let generic = |k: &str| k.len() < 4 || ["display", "built", "color", "retina", "lcd"].iter().any(|g| k.starts_with(g));
    if generic(&x) || generic(&y) {
        return false;
    }
    x == y || x.ends_with(&y) || y.ends_with(&x)
}

/// 从一条边出去能到的一块屏
struct Route<'a> {
    to: &'a Rect,
    lo: i64,
    hi: i64,
    via: Vec<String>,
}

/// a、b 在 side 方向上共享的那一段（排列坐标，沿边方向）；hi <= lo 表示不重叠
fn span(a: &Rect, b: &Rect, side: Side) -> (i64, i64) {
    match side {
        Side::Left | Side::Right => (a.y.max(b.y), (a.y + a.h).min(b.y + b.h)),
        Side::Top | Side::Bottom => (a.x.max(b.x), (a.x + a.w).min(b.x + b.w)),
    }
}

pub struct World {
    pub rects: Vec<Rect>,
    disabled: HashSet<String>,
    /// "电脑/屏" → 显示器型号名（认同一块显示器接在几台电脑上用）
    names: HashMap<String, String>,
}

impl World {
    /// layout：面板保存的 JSON。
    /// v2：{"devices":[{id,x,y}]}，x/y 是电脑的偏移，屏按系统坐标一比一摆。
    /// v3：{"version":3,"devices":[{id,x,y}],"displays":[{id:"电脑/屏",x,y,w,h}]}，每块屏单独摆、按实际物理大小（可被用户调大小）；
    ///     某台电脑没有逐屏记录时，按 device_rects 从它的 x/y 摆开。
    /// 都有 "links":{"disabled":["a/s|b/t"]}；可选 "away":["电脑/屏"]，见 [`Rect::away`]。
    /// devices：所有已知电脑和它们的屏。排列里没有的电脑不参与。
    pub fn new(layout: &serde_json::Value, devices: &[DeviceInfo]) -> World {
        let mut offs: HashMap<&str, (i64, i64)> = HashMap::new();
        let list = layout.get("devices").or_else(|| layout.get("rects")).and_then(|v| v.as_array());
        for p in list.into_iter().flatten() {
            let (Some(id), Some(x), Some(y)) = (
                p.get("id").and_then(|v| v.as_str()),
                p.get("x").and_then(|v| v.as_f64()),
                p.get("y").and_then(|v| v.as_f64()),
            ) else {
                continue;
            };
            offs.insert(id, (x.round() as i64, y.round() as i64));
        }
        let v3 = layout.get("version").and_then(|v| v.as_u64()).unwrap_or(0) >= 3;
        let mut per: HashMap<String, (i64, i64, i64, i64)> = HashMap::new();
        for p in layout.get("displays").and_then(|v| v.as_array()).into_iter().flatten() {
            let n = |k: &str| p.get(k).and_then(|v| v.as_f64()).map(|v| v.round() as i64);
            if let (Some(id), Some(x), Some(y), Some(w), Some(h)) = (p.get("id").and_then(|v| v.as_str()), n("x"), n("y"), n("w"), n("h")) {
                if w > 0 && h > 0 {
                    per.insert(id.to_string(), (x, y, w, h));
                }
            }
        }
        let away: HashSet<String> = away_list(layout).into_iter().collect();
        let mut rects = Vec::new();
        let names: HashMap<String, String> = devices.iter().flat_map(|d| d.displays.iter().map(move |s| (format!("{}/{}", d.id, s.id), s.name.clone()))).collect();
        for d in devices {
            let off = offs.get(d.id.as_str()).copied();
            let defaults = if v3 { device_rects(&d.displays) } else { vec![] };
            for (i, s) in d.displays.iter().enumerate() {
                let r = if let Some(&r) = per.get(&format!("{}/{}", d.id, s.id)) {
                    r
                } else if let Some(off) = off {
                    if v3 {
                        let (x, y, w, h) = defaults[i];
                        (off.0 + x, off.1 + y, w, h)
                    } else {
                        (off.0 + s.x as i64, off.1 + s.y as i64, s.width as i64, s.height as i64)
                    }
                } else {
                    continue;
                };
                rects.push(Rect {
                    dev: d.id.clone(),
                    display: s.id.clone(),
                    x: r.0,
                    y: r.1,
                    w: r.2,
                    h: r.3,
                    nx: s.x as i64,
                    ny: s.y as i64,
                    nw: s.width.max(1) as i64,
                    nh: s.height.max(1) as i64,
                    away: away.contains(&format!("{}/{}", d.id, s.id)),
                    shows: false,
                    dark: false,
                });
            }
        }
        let disabled = layout
            .pointer("/links/disabled")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
            .unwrap_or_default();
        World { rects, disabled, names }
    }

    fn blocked(&self, a: &Rect, b: &Rect) -> bool {
        let (ka, kb) = (a.key(), b.key());
        let k = if ka < kb { format!("{ka}|{kb}") } else { format!("{kb}|{ka}") };
        self.disabled.contains(&k)
    }

    fn rect(&self, dev: &str, display: &str) -> Option<&Rect> {
        self.rects.iter().find(|r| r.dev == dev && r.display == display)
    }

    /// 本机哪两块屏在排列里被别的电脑的屏隔开了（"屏 id"，两个方向都列）。
    /// 系统里它们可能紧挨着（比如 True_Dragon 的笔记本屏和 ASUS 在 Windows 里并排），光标会直接从一块走进另一块，
    /// 跳过排在中间的电脑：钩子照这个把它挡在边上，从边上推出去照常交给中间那台。
    /// 排列里挨着、或者中间只是空白的，照系统的走（不挡）
    pub fn separated(&self, me: &str) -> std::collections::HashSet<(String, String)> {
        let mine: Vec<&Rect> = self.rects.iter().filter(|r| r.dev == me && !r.away).collect();
        let others: Vec<&Rect> = self.rects.iter().filter(|r| r.dev != me && !r.away).collect();
        let mut out = std::collections::HashSet::new();
        for a in &mine {
            for b in &mine {
                if std::ptr::eq(*a, *b) {
                    continue;
                }
                // a、b 之间的那条缝（只看左右 / 上下分开的情况，沿边方向取两块重叠或并起来的范围）
                let gap = if b.x >= a.x + a.w {
                    Some((a.x + a.w, b.x, a.y.min(b.y), (a.y + a.h).max(b.y + b.h)))
                } else if a.x >= b.x + b.w {
                    Some((b.x + b.w, a.x, a.y.min(b.y), (a.y + a.h).max(b.y + b.h)))
                } else if b.y >= a.y + a.h {
                    Some((a.x.min(b.x), (a.x + a.w).max(b.x + b.w), a.y + a.h, b.y))
                } else if a.y >= b.y + b.h {
                    Some((a.x.min(b.x), (a.x + a.w).max(b.x + b.w), b.y + b.h, a.y))
                } else {
                    None
                };
                let Some((x0, x1, y0, y1)) = gap else { continue };
                if x1 <= x0 && y1 <= y0 {
                    continue;
                }
                let between = others.iter().any(|o| {
                    let ox = (o.x + o.w).min(x1.max(x0 + 1)) > o.x.max(x0);
                    let oy = (o.y + o.h).min(y1.max(y0 + 1)) > o.y.max(y0);
                    ox && oy
                });
                if between {
                    out.insert((a.display.clone(), b.display.clone()));
                }
            }
        }
        out
    }

    /// 从 a 的 side 边出去，贴着的屏（不含 a 自己、给别的电脑用的屏、用户断开的连接），以及共享的那一段（排列坐标，沿边方向）
    fn touching(&self, a: &Rect, side: Side) -> Vec<(&Rect, i64, i64)> {
        self.rects.iter().filter_map(|b| {
            if std::ptr::eq(a, b) || a.away || b.away || self.blocked(a, b) {
                return None;
            }
            let touch = match side {
                Side::Right => a.x + a.w == b.x,
                Side::Left => b.x + b.w == a.x,
                Side::Bottom => a.y + a.h == b.y,
                Side::Top => b.y + b.h == a.y,
            };
            if !touch {
                return None;
            }
            let (lo, hi) = span(a, b, side);
            (hi > lo).then_some((b, lo, hi))
        })
        .collect()
    }

    /// 从 a 的 side 边出去能到的电脑的屏。贴着的电脑在（reachable）就直接到它；
    /// 贴着的电脑暂时不在（锁屏、睡眠、离线、软件没开…）就像拔掉了一块显示器：穿过它（和它后面同样不在的电脑），
    /// 接到同一方向上紧挨着它的下一台在的电脑，共享段按 a 和那台自己的重叠算（中间那台不在了，两边直接对上）。
    /// 只穿过排列里真的挨着的电脑，不会跨过空白接到远处的电脑。直接挨着的排在前面。
    fn routes(&self, a: &Rect, side: Side, reachable: &dyn Fn(&str) -> bool) -> Vec<Route<'_>> {
        let mut out = self.routes_all(a, side, reachable);
        // 同一块显示器接在本机和别的电脑上（排列里两份叠在一起）：本机那份没给别人用时，光标走本机自己的那份，
        // 不交给别的电脑上的那份（那份多半没在显示那台，光标会被那台夹到别的屏上，看着像跳到了最左边）
        out.retain(|r| !self.mine_too(&a.dev, r.to));
        // 一块显示器叠着几份都能去：确知它在显示哪台，就只交给那份
        let known: Vec<&Rect> = out.iter().map(|r| r.to).filter(|t| t.shows).collect();
        out.retain(|r| r.to.shows || !known.iter().any(|k| self.same_stack(k, r.to)));
        out
    }

    /// a、b 是同一块显示器在两台电脑上的两份（同型号、排列里叠在一起）
    fn same_stack(&self, a: &Rect, b: &Rect) -> bool {
        let overlap = (a.x + a.w).min(b.x + b.w) > a.x.max(b.x) && (a.y + a.h).min(b.y + b.h) > a.y.max(b.y);
        a.dev != b.dev && overlap && matches!((self.names.get(&a.key()), self.names.get(&b.key())), (Some(x), Some(y)) if same_monitor(x, y))
    }

    /// b（别的电脑的屏）是不是本机 dev 也接着、而且本机这份没标给别人用的同一块显示器
    fn mine_too(&self, dev: &str, b: &Rect) -> bool {
        let Some(name) = self.names.get(&b.key()) else { return false };
        // 还要在排列里叠在一起（共享屏两份是叠着摆的）：两台电脑各接一台同型号、但不是同一块的显示器时照常相通
        let overlap = |m: &Rect| (m.x + m.w).min(b.x + b.w) > m.x.max(b.x) && (m.y + m.h).min(b.y + b.h) > m.y.max(b.y);
        self.rects.iter().any(|m| m.dev == dev && !m.away && overlap(m) && self.names.get(&m.key()).is_some_and(|n| same_monitor(n, name)))
    }

    fn routes_all(&self, a: &Rect, side: Side, reachable: &dyn Fn(&str) -> bool) -> Vec<Route<'_>> {
        let mut out: Vec<Route> = Vec::new();
        let mut bridged: Vec<Route> = Vec::new();
        for (b, lo, hi) in self.touching(a, side) {
            if b.dev == a.dev && !b.dark {
                continue;
            }
            if reachable(&b.dev) && !b.dark {
                out.push(Route { to: b, lo, hi, via: vec![] });
            } else {
                // 不可用的电脑、或关着的显示器（本机自己的也算）：穿过去接下一块
                let via = if b.dev == a.dev { vec![] } else { vec![b.dev.clone()] };
                self.bridge(a, b, side, reachable, via, &mut bridged, 0);
            }
        }
        for r in bridged {
            if !out.iter().any(|o| std::ptr::eq(o.to, r.to)) {
                out.push(r);
            }
        }
        out
    }

    fn bridge<'a>(&'a self, a: &Rect, skip: &Rect, side: Side, reachable: &dyn Fn(&str) -> bool, via: Vec<String>, out: &mut Vec<Route<'a>>, depth: usize) {
        if depth > 8 {
            return;
        }
        for (c, _, _) in self.touching(skip, side) {
            if c.dev == a.dev && !c.dark {
                continue;
            }
            if reachable(&c.dev) && !c.dark {
                let (lo, hi) = span(a, c, side);
                if hi > lo && !out.iter().any(|o| std::ptr::eq(o.to, c)) {
                    out.push(Route { to: c, lo, hi, via: via.clone() });
                }
            } else {
                let mut v = via.clone();
                if !v.contains(&c.dev) && c.dev != a.dev {
                    v.push(c.dev.clone());
                }
                self.bridge(a, c, side, reachable, v, out, depth + 1);
            }
        }
    }

    /// 本机所有通往 reachable 里电脑的边。reachable 之外的电脑（离线、锁屏…）不生成，但会像拔掉的显示器一样被跳过：见 [`World::routes`]。
    pub fn zones(&self, me: &str, reachable: &dyn Fn(&str) -> bool) -> Vec<Zone> {
        let mut out = Vec::new();
        for a in self.rects.iter().filter(|r| r.dev == me && !r.dark) {
            for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
                for r in self.routes(a, side, reachable) {
                    let (from, to) = (a.zone_bound(side, r.lo), a.zone_bound(side, r.hi));
                    let at = a.edge(side);
                    out.push(Zone { display: a.display.clone(), side, from, to, at, target_dev: r.to.dev.clone(), via: r.via });
                }
            }
        }
        out
    }

    /// 光标在 dev 的 display 上、系统坐标 (x, y)，往 side 推出去，落到哪里。
    /// 沿边方向的位置原样保留（排列坐标里是同一条线）；落点在新屏里往里收一个像素。
    pub fn cross(&self, dev: &str, display: &str, side: Side, x: i32, y: i32, reachable: &dyn Fn(&str) -> bool) -> Option<Landing> {
        let a = self.rect(dev, display)?;
        let along = a.to_world(side, match side {
            Side::Left | Side::Right => y as i64,
            Side::Top | Side::Bottom => x as i64,
        });
        let routes = self.routes(a, side, reachable);
        let r = routes.iter().find(|r| along >= r.lo && along < r.hi)?;
        let (b, lo, hi) = (r.to, r.lo, r.hi);
        let along = along.clamp(lo, hi - 1);
        let n = b.to_native(side, along, false).clamp(
            match side { Side::Left | Side::Right => b.ny, _ => b.nx } as i32,
            match side { Side::Left | Side::Right => b.ny + b.nh - 1, _ => b.nx + b.nw - 1 } as i32,
        );
        // 落点要在那一侧往回的那段边里（换算取整会差一个像素：12-17 TD→外星人落在 y=129，回 TD 的边从 130 开始，推回去过不去）
        let (zlo, zhi) = (b.zone_bound(side, lo), b.zone_bound(side, hi) - 1);
        let n = if zlo <= zhi { n.clamp(zlo, zhi) } else { n };
        let opposite = match side {
            Side::Right => Side::Left,
            Side::Left => Side::Right,
            Side::Bottom => Side::Top,
            Side::Top => Side::Bottom,
        };
        let e = b.edge(opposite);
        let (lx, ly) = match side {
            Side::Left | Side::Right => (e, n),
            Side::Top | Side::Bottom => (n, e),
        };
        Some(Landing { dev: b.dev.clone(), display: b.display.clone(), x: lx, y: ly })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn disp(id: &str, w: u32, h: u32, x: i32, y: i32) -> Display {
        Display { id: id.into(), name: id.into(), width: w, height: h, x, y, physical_mm: [0, 0], scale: 1.0 }
    }

    fn devices() -> Vec<DeviceInfo> {
        vec![
            DeviceInfo { id: "pc".into(), name: "PC".into(), os: "windows".into(), displays: vec![disp("main", 2560, 1440, 0, 0), disp("side", 1080, 1920, -1080, -240)] },
            DeviceInfo { id: "mac".into(), name: "Mac".into(), os: "macos".into(), displays: vec![disp("builtin", 1512, 982, 0, 0)] },
            DeviceInfo { id: "far".into(), name: "Far".into(), os: "macos".into(), displays: vec![disp("builtin", 1920, 1080, 0, 0)] },
        ]
    }

    #[test]
    fn crossing_right_edge_lands_on_neighbour() {
        // Mac 贴在 PC 主屏右边，上边对齐；Far 远远放着不挨着
        let layout = json!({"devices":[{"id":"pc","x":0,"y":0},{"id":"mac","x":2560,"y":100},{"id":"far","x":9000,"y":0}]});
        let w = World::new(&layout, &devices());
        let all = |_: &str| true;
        let zones = w.zones("pc", &all);
        assert_eq!(zones, vec![Zone { display: "main".into(), side: Side::Right, from: 100, to: 1082, at: 2559, target_dev: "mac".into(), via: vec![] }]);
        let l = w.cross("pc", "main", Side::Right, 2559, 600, &all).unwrap();
        assert_eq!(l, Landing { dev: "mac".into(), display: "builtin".into(), x: 0, y: 500 });
        // 共享段之外推不过去
        assert!(w.cross("pc", "main", Side::Right, 2559, 50, &all).is_none());
        // 回来：Mac 左边出去回到 PC
        let back = w.cross("mac", "builtin", Side::Left, 0, 500, &all).unwrap();
        assert_eq!(back, Landing { dev: "pc".into(), display: "main".into(), x: 2559, y: 600 });
        // 不挨着的电脑之间没有边
        assert!(w.zones("far", &all).is_empty());
    }

    #[test]
    fn disabled_and_unreachable_links() {
        let layout = json!({"devices":[{"id":"pc","x":0,"y":0},{"id":"mac","x":2560,"y":0}],"links":{"disabled":["mac/builtin|pc/main"]}});
        let w = World::new(&layout, &devices());
        assert!(w.zones("pc", &|_| true).is_empty());
        let layout = json!({"devices":[{"id":"pc","x":0,"y":0},{"id":"mac","x":2560,"y":0}]});
        let w = World::new(&layout, &devices());
        assert!(w.zones("pc", &|d| d != "mac").is_empty());
    }

    #[test]
    fn rotated_screen_keeps_its_real_size() {
        // 竖着用的 27 寸（2160x3840）：系统按面板报横的毫米数，或者已经转好的，都按真实大小算；缩放不同也一样
        let mut a = disp("asus", 2160, 3840, 0, 0);
        a.physical_mm = [597, 336];
        let mut b = a.clone();
        b.physical_mm = [336, 597];
        assert_eq!(base_size(&a), base_size(&b));
        assert_eq!(base_size(&a), (1344, 2389));
        let mut c = disp("asus", 1080, 1920, 0, 0);
        c.physical_mm = [597, 336];
        c.scale = 0.5;
        assert_eq!(base_size(&c).0, 1344, "像素少一半（缩放 200%）实际大小不变");
        // 物理尺寸横竖都对不上（坏 EDID）：照旧按像素估
        let mut d = disp("bad", 2160, 3840, 0, 0);
        d.physical_mm = [500, 500];
        assert_eq!(base_size(&d), (2160, 3840));
    }

    #[test]
    fn v3_physical_sizes_and_per_display_positions() {
        // 27 寸 4K（Windows 150%）和 13 寸 Mac：v3 里按实际大小摆，交接按比例换算
        let mut big = disp("main", 3840, 2160, 0, 0);
        big.physical_mm = [597, 336];
        big.scale = 1.5;
        let mut small = disp("builtin", 1512, 982, 0, 0);
        small.physical_mm = [302, 196];
        assert_eq!(base_size(&big), (2388, 1343));
        assert_eq!(base_size(&small), (1208, 785));
        let devs = vec![
            DeviceInfo { id: "pc".into(), name: "PC".into(), os: "windows".into(), displays: vec![big] },
            DeviceInfo { id: "mac".into(), name: "Mac".into(), os: "macos".into(), displays: vec![small] },
        ];
        // Mac 贴在 PC 右边、垂直居中
        let layout = json!({"version":3,"devices":[{"id":"pc","x":0,"y":0},{"id":"mac","x":2388,"y":279}],
            "displays":[{"id":"pc/main","x":0,"y":0,"w":2388,"h":1343},{"id":"mac/builtin","x":2388,"y":279,"w":1208,"h":785}]});
        let w = World::new(&layout, &devs);
        let z = w.zones("pc", &|_| true);
        assert_eq!(z.len(), 1);
        // 共享段 279..1064（排列单位）= PC 上第 449..1711 行像素（不含 1711）
        assert_eq!((z[0].at, z[0].from, z[0].to), (3839, 449, 1711));
        // PC 中间那一行（1080）→ Mac 的正中间附近
        let l = w.cross("pc", "main", Side::Right, 3839, 1080, &|_| true).unwrap();
        assert_eq!((l.dev.as_str(), l.x), ("mac", 0));
        assert!((l.y - 491).abs() <= 2, "{l:?}");
        // 回去：落在 PC 原来那一行附近
        let back = w.cross("mac", "builtin", Side::Left, 0, l.y, &|_| true).unwrap();
        assert_eq!(back.x, 3839);
        assert!((back.y - 1080).abs() <= 3, "{back:?}");
    }

    #[test]
    fn device_rects_keep_system_arrangement() {
        // 竖屏在主屏左边、往上错开 240 像素；都给可信的物理尺寸
        let mut main = disp("main", 2560, 1440, 0, 0);
        main.physical_mm = [597, 336];
        let mut side = disp("side", 1080, 1920, -1080, -240);
        side.physical_mm = [336, 597];
        let r = device_rects(&[main, side]);
        assert_eq!(r[0], (0, 0, 2388, 1343));
        assert_eq!(r[1].0, -r[1].2); // 贴在左边
        assert_eq!(r[1].1, -224); // 错开的 240 像素按比例换算
        // v3 里没有逐屏记录的电脑按这个摆
        let devs = vec![DeviceInfo { id: "pc".into(), name: "PC".into(), os: "windows".into(), displays: vec![disp("main", 2560, 1440, 0, 0), disp("side", 1080, 1920, -1080, -240)] }];
        let w = World::new(&json!({"version":3,"devices":[{"id":"pc","x":100,"y":0}]}), &devs);
        assert_eq!(w.rects.len(), 2);
        assert_eq!(w.rects[0].x, 100);
    }

    #[test]
    fn same_monitor_by_model_name() {
        assert!(same_monitor("ASUS PA279", "PA279"));
        assert!(same_monitor("AW2726DL", "aw2726dl"));
        assert!(!same_monitor("Display 1", "Display 1"));
        assert!(!same_monitor("Built-in Retina Display", "Built-in Retina Display"));
        assert!(!same_monitor("内建显示器", "内建显示器"));
        assert!(!same_monitor("PA279", "PA278"));
    }

    /// 真机排列（12-15）：外星人、ASUS 同时接 Mac 和 TD，两份叠在同一位置；TD 笔记本在最左，LexZeon 在最右。
    /// Mac 鼠标在外星人上往右：该进 Mac 自己的 ASUS，不能交给 TD 那份 ASUS（TD 已摘掉，会被夹到最左的笔记本屏）
    fn shared_world(away: serde_json::Value) -> World {
        let d = |id: &str, name: &str, w: u32, h: u32, x: i32, y: i32| Display { id: id.into(), name: name.into(), width: w, height: h, x, y, physical_mm: [0, 0], scale: 1.0 };
        let devs = vec![
            DeviceInfo { id: "td".into(), name: "TD".into(), os: "windows".into(), displays: vec![d("DISPLAY1", "Display 1", 1920, 1200, 0, 0), d("DISPLAY6", "AW2726DL", 2560, 1440, 1920, 0), d("DISPLAY5", "ASUS PA279", 2160, 3840, 4480, -1417)] },
            DeviceInfo { id: "mac".into(), name: "Mac".into(), os: "macos".into(), displays: vec![d("3", "AW2726DL", 2560, 1440, 0, 0), d("5", "ASUS PA279", 1080, 1920, 2560, -547)] },
            DeviceInfo { id: "lex".into(), name: "LexZeon".into(), os: "windows".into(), displays: vec![d("DISPLAY1", "Display 1", 1920, 1200, 0, 0)] },
        ];
        let layout = json!({"version":3,"devices":[{"id":"td","x":0,"y":0},{"id":"mac","x":0,"y":0},{"id":"lex","x":3728,"y":240}],
            "displays":[
                {"id":"td/DISPLAY6","x":0,"y":0,"w":2364,"h":1330},{"id":"td/DISPLAY5","x":2364,"y":-547,"w":1364,"h":2425},{"id":"td/DISPLAY1","x":-1376,"y":240,"w":1376,"h":860},
                {"id":"mac/3","x":0,"y":0,"w":2364,"h":1330},{"id":"mac/5","x":2364,"y":-547,"w":1364,"h":2425},
                {"id":"lex/DISPLAY1","x":3728,"y":240,"w":1360,"h":850}],
            "away": away});
        World::new(&layout, &devs)
    }

    /// 真机 12-17：True_Dragon 的 ASUS 摆在 Mac 右边（和 Mac 的 ASUS 叠着），笔记本屏在 Mac 左边。
    /// Windows 里笔记本屏和 ASUS 挨着，光标直接走过去跳过了 Mac：这两块屏算「被隔开」，钩子挡在边上
    #[test]
    fn own_screens_with_another_computer_between_are_separated() {
        let w = shared_world(json!(["td/DISPLAY6", "mac/5"]));
        let s = w.separated("td");
        assert!(s.contains(&("DISPLAY1".to_string(), "DISPLAY5".to_string())), "{s:?}");
        assert!(s.contains(&("DISPLAY5".to_string(), "DISPLAY1".to_string())));
        // 摘掉的屏不算
        assert!(!s.iter().any(|(a, b)| a == "DISPLAY6" || b == "DISPLAY6"));
        // 中间只是空白：不挡（照系统的走）
        let mut gap = shared_world(json!(["td/DISPLAY6", "mac/5"]));
        gap.rects.retain(|r| r.dev != "mac");
        assert!(gap.separated("td").is_empty());
        // Mac 自己两块屏挨着：不挡
        assert!(w.separated("mac").is_empty());
    }

    /// 显示器关了（关机、待机、没信号）：像拔掉一样，光标穿过它接到同一方向紧挨着的下一块；
    /// 开回来照旧。本机自己那块关了也一样（Mac 外星人往右，ASUS 关着 → 直接到 LexZeon）
    #[test]
    fn dark_monitor_is_skipped_like_unplugged() {
        let all = |_: &str| true;
        let mut w = shared_world(json!(["td/DISPLAY6", "td/DISPLAY5"]));
        assert!(w.cross("mac", "3", Side::Right, 2559, 500, &all).is_none(), "ASUS 开着：外星人右边是 Mac 自己的 ASUS");
        for r in w.rects.iter_mut().filter(|r| r.display == "5" || r.display == "DISPLAY5") {
            r.dark = true;
        }
        let z = w.zones("mac", &all);
        let to = w.cross("mac", "3", Side::Right, 2559, 300, &all).map(|l| l.dev);
        assert_eq!(to, Some("lex".into()), "{z:?}");
        assert!(z.iter().all(|z| z.display != "5"), "关着的屏不会是起点：{z:?}");
        assert!(z.iter().filter(|z| z.target_dev == "lex").all(|z| z.via.is_empty()), "本机自己的屏关着不算跳过了电脑：{z:?}");
        // LexZeon 往左：穿过关着的 ASUS 回到 Mac 外星人
        assert_eq!(w.cross("lex", "DISPLAY1", Side::Left, 0, 300, &all).map(|l| (l.dev, l.display)), Some(("mac".into(), "3".into())), "{:?}", w.zones("lex", &all));
        // 开回来：照旧
        for r in w.rects.iter_mut() {
            r.dark = false;
        }
        assert!(w.cross("mac", "3", Side::Right, 2559, 300, &all).is_none());
        assert_eq!(w.cross("lex", "DISPLAY1", Side::Left, 0, 300, &all).map(|l| (l.dev, l.display)), Some(("mac".into(), "5".into())));
    }

    #[test]
    fn shared_monitor_prefers_own_copy() {
        let w = shared_world(json!(["td/DISPLAY6"]));
        let all = |_: &str| true;
        // Mac 外星人右边：没有通往 TD 的边（ASUS 是 Mac 自己也接着的）
        assert!(w.zones("mac", &all).iter().all(|z| !(z.display == "3" && z.side == Side::Right)), "{:?}", w.zones("mac", &all));
        assert!(w.cross("mac", "3", Side::Right, 2559, 500, &all).is_none());
        // Mac 外星人左边照样到 TD 笔记本；Mac ASUS 右边照样到 LexZeon
        assert_eq!(w.cross("mac", "3", Side::Left, 0, 500, &all).map(|l| l.dev), Some("td".into()));
        assert_eq!(w.cross("mac", "5", Side::Right, 3639, 300, &all).map(|l| l.dev), Some("lex".into()), "{:?}", w.zones("mac", &all));
        // 两台各接一台同型号的显示器、并排摆着（不是同一块）：照常相通
        let mut far = shared_world(json!(["td/DISPLAY6"]));
        for r in far.rects.iter_mut().filter(|r| r.dev == "td" && r.display == "DISPLAY5") {
            r.x = 3728 + 1360;
            r.y = 240;
        }
        for r in far.rects.iter_mut().filter(|r| r.dev == "lex") {
            r.y = 5000;
        }
        assert_eq!(far.cross("mac", "5", Side::Right, 3639, 300, &all).map(|l| l.dev), None, "挪开后右边没有东西");
        for r in far.rects.iter_mut().filter(|r| r.dev == "td" && r.display == "DISPLAY5") {
            r.x = 3728;
        }
        assert_eq!(far.cross("mac", "5", Side::Right, 3639, 300, &all).map(|l| l.dev), Some("td".into()), "并排的同型号屏照常相通");
        // Mac 这份 ASUS 标给了 TD（away）：外星人右边就交给 TD 那份
        let w = shared_world(json!(["td/DISPLAY6", "mac/5"]));
        assert_eq!(w.cross("mac", "3", Side::Right, 2559, 500, &all).map(|l| (l.dev, l.display)), Some(("td".into(), "DISPLAY5".into())));
    }

    /// 真机 12-17 20:10 的排列：TD 笔记本 | Mac Studio 外星人 | ASUS（Mac Studio、LexZeon 两份叠着）| LexZeon 笔记本。
    /// 不管 ASUS 归谁：从任何一条边出去，落点都在能用的屏上，原路推回去一定回到出发的那台（不会回不来、不会来回弹）
    #[test]
    fn every_crossing_can_come_back() {
        let d = |id: &str, name: &str, w: u32, h: u32, x: i32, y: i32| Display { id: id.into(), name: name.into(), width: w, height: h, x, y, physical_mm: [0, 0], scale: 1.0 };
        let devs = vec![
            DeviceInfo { id: "td".into(), name: "TRUE_DRAGON".into(), os: "windows".into(), displays: vec![d("DISPLAY1", "Display 1", 1920, 1200, 0, 0)] },
            DeviceInfo { id: "mac".into(), name: "Mac Studio".into(), os: "macos".into(), displays: vec![d("4", "AW2726DL", 1280, 720, 0, 0), d("5", "ASUS PA279", 846, 1504, 1280, -353)] },
            DeviceInfo { id: "lex".into(), name: "LEXZEON".into(), os: "windows".into(), displays: vec![d("DISPLAY2", "ATNA60HC04-0", 3840, 2400, 0, 0), d("DISPLAY1", "ASUS PA279", 2160, 3840, -2160, -715)] },
        ];
        let all = |_: &str| true;
        for owner in ["lex", "mac"] {
            let layout = json!({"version":3,"devices":[{"id":"lex","x":0,"y":0},{"id":"mac","x":-3728,"y":-250},{"id":"td","x":-5104,"y":-10}],
                "displays":[
                    {"id":"lex/DISPLAY2","x":0,"y":0,"w":1360,"h":850},{"id":"lex/DISPLAY1","x":-1364,"y":-797,"w":1364,"h":2425},
                    {"id":"mac/4","x":-3728,"y":-250,"w":2364,"h":1330},{"id":"mac/5","x":-1364,"y":-797,"w":1364,"h":2425},
                    {"id":"td/DISPLAY1","x":-5104,"y":-10,"w":1376,"h":860}],
                "away": if owner == "lex" { json!(["mac/5"]) } else { json!(["lex/DISPLAY1"]) }});
            let mut w = World::new(&layout, &devs);
            // 和 Engine::world 一样：共享屏照归属
            for r in w.rects.iter_mut().filter(|r| r.display == "5" || (r.dev == "lex" && r.display == "DISPLAY1")) {
                r.away = r.dev != owner;
                r.shows = r.dev == owner;
            }
            let mut crossings = 0;
            for me in ["td", "mac", "lex"] {
                let zones = w.zones(me, &all);
                for z in &zones {
                    let back = match z.side { Side::Left => Side::Right, Side::Right => Side::Left, Side::Top => Side::Bottom, Side::Bottom => Side::Top };
                    for along in (z.from..z.to).step_by(((z.to - z.from) / 8).max(1) as usize) {
                        let (x, y) = match z.side { Side::Left | Side::Right => (z.at, along), _ => (along, z.at) };
                        let l = w.cross(me, &z.display, z.side, x, y, &all).unwrap_or_else(|| panic!("ASUS 归 {owner}：{me}/{} {:?} ({x},{y}) 有边却过不去", z.display, z.side));
                        let land = w.rects.iter().find(|r| r.dev == l.dev && r.display == l.display).unwrap();
                        assert!(!land.away && !land.dark, "ASUS 归 {owner}：{me}/{} 出去落在不能用的屏 {l:?}", z.display);
                        assert_ne!(l.dev, me);
                        let r = w.cross(&l.dev, &l.display, back, l.x, l.y, &all);
                        assert_eq!(r.as_ref().map(|r| r.dev.as_str()), Some(me), "ASUS 归 {owner}：{me}/{} ({x},{y}) 去了 {l:?}，原路回不来：{r:?}", z.display);
                        crossings += 1;
                    }
                }
            }
            assert!(crossings > 20, "{crossings}");
            // 外星人往右：ASUS 归 LexZeon 就交给 LexZeon；归 Mac Studio 就是 Mac 自己的 ASUS（不交出）
            let to = w.cross("mac", "4", Side::Right, 1279, 300, &all).map(|l| l.dev);
            assert_eq!(to.as_deref(), if owner == "lex" { Some("lex") } else { None });
        }
    }

    #[test]
    fn stacked_copies_route_to_the_one_showing() {
        // LexZeon 左边贴着 ASUS（Mac、TD 两份叠着）：确知在显示 TD，就交给 TD；在显示 Mac，就交给 Mac
        let all = |_: &str| true;
        for who in ["td", "mac"] {
            let mut w = shared_world(json!(["td/DISPLAY6"]));
            for r in w.rects.iter_mut().filter(|r| r.dev == who && (r.display == "DISPLAY5" || r.display == "5")) {
                r.shows = true;
            }
            let z: Vec<String> = w.zones("lex", &all).into_iter().filter(|z| z.side == Side::Left).map(|z| z.target_dev).collect();
            assert_eq!(z, vec![who.to_string()], "在显示 {who}");
        }
        // 不知道在显示谁：两份都在（照旧）
        let w = shared_world(json!(["td/DISPLAY6"]));
        assert_eq!(w.zones("lex", &all).into_iter().filter(|z| z.side == Side::Left).count(), 2);
    }

    #[test]
    fn away_display_has_no_routes() {
        // PC 的竖屏左边贴着 Mac；竖屏切到了 Mac 的输入（标成 away）：PC 和 Mac 之间不再相通
        let layout = json!({"devices":[{"id":"pc","x":0,"y":0},{"id":"mac","x":-2592,"y":0}],"away":["pc/side"]});
        let w = World::new(&layout, &devices());
        assert!(w.zones("pc", &|_| true).is_empty());
        assert!(w.zones("mac", &|_| true).is_empty());
        assert!(w.cross("mac", "builtin", Side::Right, 1511, 10, &|_| true).is_none());
        // 屏还在排列里（占着位置），只是不通
        assert_eq!(w.rects.len(), 3);
        assert_eq!(away_displays(&layout, "pc"), HashSet::from(["side".to_string()]));
        assert!(away_displays(&layout, "mac").is_empty());
        // 主屏右边的 Mac 不受影响
        let layout = json!({"devices":[{"id":"pc","x":0,"y":0},{"id":"mac","x":2560,"y":0}],"away":["pc/side"]});
        assert_eq!(World::new(&layout, &devices()).zones("pc", &|_| true).len(), 1);
    }

    #[test]
    fn secondary_display_with_negative_origin() {
        // Mac 放在 PC 竖屏的左边：竖屏系统坐标 x=-1080..0, y=-240..1680
        let layout = json!({"devices":[{"id":"pc","x":0,"y":0},{"id":"mac","x":-2592,"y":0}]});
        let w = World::new(&layout, &devices());
        let z = w.zones("pc", &|_| true);
        assert_eq!(z.len(), 1);
        assert_eq!((z[0].side, z[0].at, z[0].from, z[0].to), (Side::Left, -1080, 0, 982));
        let l = w.cross("pc", "side", Side::Left, -1080, 10, &|_| true).unwrap();
        assert_eq!((l.x, l.y), (1511, 10));
    }

    #[test]
    fn skipped_computer_bridges_its_neighbours() {
        // PC | Mac | Far 一字排开；Mac 锁屏/离线时 PC 和 Far 临时接上，Mac 回来后恢复原样
        let layout = json!({"devices":[{"id":"pc","x":0,"y":0},{"id":"mac","x":2560,"y":0},{"id":"far","x":4072,"y":0}]});
        let w = World::new(&layout, &devices());
        let all = |_: &str| true;
        let z = w.zones("pc", &all);
        assert_eq!(z.len(), 1);
        assert_eq!((z[0].target_dev.as_str(), z[0].via.len()), ("mac", 0));
        let no_mac = |d: &str| d != "mac";
        let z = w.zones("pc", &no_mac);
        assert_eq!(z.len(), 1, "{z:?}");
        assert_eq!(z[0].target_dev, "far");
        assert_eq!(z[0].via, vec!["mac".to_string()]);
        // 共享段按 PC 和 Far 自己的重叠（1080 行），不是被 Mac 的高度（982）截短
        assert_eq!((z[0].from, z[0].to), (0, 1080));
        let l = w.cross("pc", "main", Side::Right, 2559, 1000, &no_mac).unwrap();
        assert_eq!(l, Landing { dev: "far".into(), display: "builtin".into(), x: 0, y: 1000 });
        let back = w.cross("far", "builtin", Side::Left, 0, 1000, &no_mac).unwrap();
        assert_eq!((back.dev.as_str(), back.x, back.y), ("pc", 2559, 1000));
        // Far 也不在：没有可接的，PC 右边不通
        assert!(w.zones("pc", &|d| d == "pc").is_empty());
        // 用户断开了 PC 和 Mac 之间的连接：不会绕过 Mac 接到 Far
        let layout = json!({"devices":[{"id":"pc","x":0,"y":0},{"id":"mac","x":2560,"y":0},{"id":"far","x":4072,"y":0}],"links":{"disabled":["mac/builtin|pc/main"]}});
        assert!(World::new(&layout, &devices()).zones("pc", &no_mac).is_empty());
        // 隔着空白的电脑不接：Far 和 Mac 之间留了缝
        let layout = json!({"devices":[{"id":"pc","x":0,"y":0},{"id":"mac","x":2560,"y":0},{"id":"far","x":4500,"y":0}]});
        assert!(World::new(&layout, &devices()).zones("pc", &no_mac).is_empty());
    }

    #[test]
    fn skips_several_and_multi_screen_computers() {
        // A | B(两块屏并排) | C | D：B、C 都不在，A 直接接 D；B 的两块屏都穿过去
        let d = |id: &str, n: usize| DeviceInfo { id: id.into(), name: id.into(), os: "windows".into(), displays: (0..n).map(|i| disp(&format!("s{i}"), 1000, 800, i as i32 * 1000, 0)).collect() };
        let devs = vec![d("a", 1), d("b", 2), d("c", 1), d("d", 1)];
        let layout = json!({"devices":[{"id":"a","x":0,"y":0},{"id":"b","x":1000,"y":0},{"id":"c","x":3000,"y":0},{"id":"d","x":4000,"y":0}]});
        let w = World::new(&layout, &devs);
        let here = |x: &str| x == "a" || x == "d";
        let z = w.zones("a", &here);
        assert_eq!(z.len(), 1, "{z:?}");
        assert_eq!(z[0].target_dev, "d");
        assert_eq!(z[0].via, vec!["b".to_string(), "c".to_string()]);
        let z = w.zones("d", &here);
        assert_eq!((z[0].target_dev.as_str(), z[0].side), ("a", Side::Left));
        // 只有 C 不在：A 照常到 B，B 的右屏接 D
        let no_c = |x: &str| x != "c";
        assert_eq!(w.zones("a", &no_c)[0].target_dev, "b");
        let z = w.zones("b", &no_c);
        assert!(z.iter().any(|z| z.display == "s1" && z.target_dev == "d" && z.via == vec!["c".to_string()]), "{z:?}");
    }
}
