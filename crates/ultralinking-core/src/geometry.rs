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
    /// 这台电脑的偏移：排列坐标 = 系统坐标 + off
    pub off: (i64, i64),
}

impl Rect {
    fn key(&self) -> String {
        format!("{}/{}", self.dev, self.display)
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
}

/// 光标落点：哪台电脑的哪块屏，那台电脑系统坐标里的位置
#[derive(Clone, Debug, PartialEq)]
pub struct Landing {
    pub dev: String,
    pub display: String,
    pub x: i32,
    pub y: i32,
}

pub struct World {
    pub rects: Vec<Rect>,
    disabled: HashSet<String>,
}

impl World {
    /// layout：面板保存的 JSON（{"devices":[{id,x,y}], "links":{"disabled":["a/s|b/t"]}}）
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
        let mut rects = Vec::new();
        for d in devices {
            let Some(&off) = offs.get(d.id.as_str()) else { continue };
            for s in &d.displays {
                rects.push(Rect {
                    dev: d.id.clone(),
                    display: s.id.clone(),
                    x: off.0 + s.x as i64,
                    y: off.1 + s.y as i64,
                    w: s.width as i64,
                    h: s.height as i64,
                    off,
                });
            }
        }
        let disabled = layout
            .pointer("/links/disabled")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
            .unwrap_or_default();
        World { rects, disabled }
    }

    fn blocked(&self, a: &Rect, b: &Rect) -> bool {
        let (ka, kb) = (a.key(), b.key());
        let k = if ka < kb { format!("{ka}|{kb}") } else { format!("{kb}|{ka}") };
        self.disabled.contains(&k)
    }

    fn rect(&self, dev: &str, display: &str) -> Option<&Rect> {
        self.rects.iter().find(|r| r.dev == dev && r.display == display)
    }

    /// 从 a 的 side 边出去，贴着的别的电脑的屏，以及共享的那一段（排列坐标，沿边方向）
    fn neighbours<'a>(&'a self, a: &'a Rect, side: Side) -> impl Iterator<Item = (&'a Rect, i64, i64)> + 'a {
        self.rects.iter().filter_map(move |b| {
            if b.dev == a.dev || self.blocked(a, b) {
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
            let (lo, hi) = match side {
                Side::Left | Side::Right => (a.y.max(b.y), (a.y + a.h).min(b.y + b.h)),
                Side::Top | Side::Bottom => (a.x.max(b.x), (a.x + a.w).min(b.x + b.w)),
            };
            (hi > lo).then_some((b, lo, hi))
        })
    }

    /// 本机所有通往 reachable 里电脑的边。reachable 之外（离线、没连上）的电脑不生成。
    pub fn zones(&self, me: &str, reachable: &dyn Fn(&str) -> bool) -> Vec<Zone> {
        let mut out = Vec::new();
        for a in self.rects.iter().filter(|r| r.dev == me) {
            for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
                for (b, lo, hi) in self.neighbours(a, side) {
                    if !reachable(&b.dev) {
                        continue;
                    }
                    let (from, to, at) = match side {
                        Side::Left | Side::Right => (
                            (lo - a.off.1) as i32,
                            (hi - a.off.1) as i32,
                            if side == Side::Right { (a.x + a.w - 1 - a.off.0) as i32 } else { (a.x - a.off.0) as i32 },
                        ),
                        Side::Top | Side::Bottom => (
                            (lo - a.off.0) as i32,
                            (hi - a.off.0) as i32,
                            if side == Side::Bottom { (a.y + a.h - 1 - a.off.1) as i32 } else { (a.y - a.off.1) as i32 },
                        ),
                    };
                    out.push(Zone { display: a.display.clone(), side, from, to, at, target_dev: b.dev.clone() });
                }
            }
        }
        out
    }

    /// 光标在 dev 的 display 上、系统坐标 (x, y)，往 side 推出去，落到哪里。
    /// 沿边方向的位置原样保留（排列坐标里是同一条线）；落点在新屏里往里收一个像素。
    pub fn cross(&self, dev: &str, display: &str, side: Side, x: i32, y: i32, reachable: &dyn Fn(&str) -> bool) -> Option<Landing> {
        let a = self.rect(dev, display)?;
        let along = match side {
            Side::Left | Side::Right => y as i64 + a.off.1,
            Side::Top | Side::Bottom => x as i64 + a.off.0,
        };
        let (b, lo, hi) = self
            .neighbours(a, side)
            .filter(|(b, _, _)| reachable(&b.dev))
            .find(|&(_, lo, hi)| along >= lo && along < hi)?;
        let along = along.clamp(lo, hi - 1);
        let (lx, ly) = match side {
            Side::Right => (b.x, along),
            Side::Left => (b.x + b.w - 1, along),
            Side::Bottom => (along, b.y),
            Side::Top => (along, b.y + b.h - 1),
        };
        Some(Landing { dev: b.dev.clone(), display: b.display.clone(), x: (lx - b.off.0) as i32, y: (ly - b.off.1) as i32 })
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
        assert_eq!(zones, vec![Zone { display: "main".into(), side: Side::Right, from: 100, to: 1082, at: 2559, target_dev: "mac".into() }]);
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
}
