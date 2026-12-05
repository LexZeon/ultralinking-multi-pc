//! 看屏：采集本机某块屏的画面，缩到对方要的大小，压成 JPEG，按对方的节奏一帧一帧发出去。
//!
//! 第一版刻意简单、能在三台电脑上直接跑：系统截屏（Mac CoreGraphics / Windows GDI，经 xcap）+ 纯 Rust JPEG。
//! 节奏靠「额度」控制：对方每收下一帧就还一个额度，网络慢或对方忙时自动降帧，不会越积越多、越看越卡。
//! 画面没变（光标也没动）就不发，静止的屏几乎不占流量。
//! 以后换成硬件 H.264/HEVC（VideoToolbox / Media Foundation）时，只换这里的 Capturer 和编码，消息不变。

use crate::geometry::Display;
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex,
};
use std::time::{Duration, Instant};

/// 一张截图：RGBA，紧密排列
pub struct Shot {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

/// 系统截屏能力
pub trait Screen: Send + Sync + 'static {
    /// 有没有截屏权限（Mac：屏幕录制）。prompt=true 时请求（Mac 第一次会弹系统授权框）
    fn permitted(&self, prompt: bool) -> bool;
    /// 截 display 的 region（相对这块屏的 0..1：x, y, w, h；None = 整块）
    fn capture(&self, display: &Display, region: Option<[f32; 4]>) -> Result<Shot, String>;
}

/// 对方想要什么样的画面
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Want {
    /// 输出最大像素（按比例缩，不放大）
    pub max_w: u32,
    pub max_h: u32,
    /// 最高帧率
    pub fps: u8,
    /// 只看屏的一部分（放大时），相对 0..1：x, y, w, h
    #[serde(default)]
    pub region: Option<[f32; 4]>,
}

impl Want {
    fn sane(mut self) -> Want {
        self.max_w = self.max_w.clamp(16, 7680);
        self.max_h = self.max_h.clamp(16, 4320);
        self.fps = self.fps.clamp(1, 60);
        self.region = self.region.and_then(|r| {
            let x = r[0].clamp(0.0, 1.0);
            let y = r[1].clamp(0.0, 1.0);
            let w = r[2].clamp(0.0, 1.0 - x);
            let h = r[3].clamp(0.0, 1.0 - y);
            // 几乎是整块屏就当整块
            (w > 0.001 && h > 0.001 && (w < 0.999 || h < 0.999)).then_some([x, y, w, h])
        });
        self
    }
}

/// 一帧
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub seq: u32,
    pub w: u32,
    pub h: u32,
    /// 这一帧对应屏上的哪一部分（相对 0..1）
    pub region: Option<[f32; 4]>,
    /// 这块屏上光标的位置（相对整块屏 0..1），不在这块屏上为 None
    pub cursor: Option<[f32; 2]>,
    pub jpeg: Vec<u8>,
}

const CREDITS: u32 = 2;

struct Ctl {
    want: Mutex<Want>,
    credit: Mutex<u32>,
    wake: Condvar,
    stop: AtomicBool,
    /// 要求下一帧不管变没变都发（换了区域、刚开始）
    force: AtomicBool,
    /// 线程已经结束（屏幕拔了、截屏一直失败、对方不在了）
    done: AtomicBool,
}

/// 一路画面。drop 即停止。
pub struct Stream {
    ctl: Arc<Ctl>,
}

impl Stream {
    /// display_of：每次截屏前取这块屏当前的几何（屏幕可能被插拔、改分辨率）；返回 None 时停止。
    /// cursor：本机光标位置（系统坐标）。send：发出一帧，返回 false 表示对方已经不在，停止。
    pub fn start(
        screen: Arc<dyn Screen>,
        want: Want,
        display_of: Box<dyn Fn() -> Option<Display> + Send>,
        cursor: Box<dyn Fn() -> (i32, i32) + Send>,
        send: Box<dyn Fn(Frame) -> bool + Send>,
    ) -> Stream {
        let ctl = Arc::new(Ctl {
            want: Mutex::new(want.sane()),
            credit: Mutex::new(CREDITS),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            force: AtomicBool::new(true),
            done: AtomicBool::new(false),
        });
        let c = ctl.clone();
        std::thread::Builder::new()
            .name("ulpc-screen".into())
            .spawn(move || {
                run(c.clone(), screen, display_of, cursor, send);
                c.done.store(true, Ordering::Release);
            })
            .expect("开截屏线程失败");
        Stream { ctl }
    }

    pub fn update(&self, want: Want) {
        let want = want.sane();
        let mut w = self.ctl.want.lock().unwrap();
        if *w != want {
            if w.region != want.region || w.max_w != want.max_w || w.max_h != want.max_h {
                self.ctl.force.store(true, Ordering::Release);
            }
            *w = want;
        }
        drop(w);
        self.ctl.wake.notify_all();
    }

    pub fn alive(&self) -> bool {
        !self.ctl.done.load(Ordering::Acquire)
    }

    /// 对方收下了一帧
    pub fn ack(&self) {
        let mut c = self.ctl.credit.lock().unwrap();
        *c = (*c + 1).min(CREDITS);
        drop(c);
        self.ctl.wake.notify_all();
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.ctl.stop.store(true, Ordering::Release);
        self.ctl.wake.notify_all();
    }
}

fn run(
    ctl: Arc<Ctl>,
    screen: Arc<dyn Screen>,
    display_of: Box<dyn Fn() -> Option<Display> + Send>,
    cursor: Box<dyn Fn() -> (i32, i32) + Send>,
    send: Box<dyn Fn(Frame) -> bool + Send>,
) {
    let mut seq = 0u32;
    let mut last_print = 0u64;
    let mut last_at = Instant::now() - Duration::from_secs(1);
    let mut fails = 0;
    loop {
        // 等额度
        {
            let mut c = ctl.credit.lock().unwrap();
            while *c == 0 && !ctl.stop.load(Ordering::Acquire) {
                // 对方可能丢了确认（重连）：等太久就自己补一个额度
                let (g, t) = ctl.wake.wait_timeout(c, Duration::from_secs(2)).unwrap();
                c = g;
                if t.timed_out() && *c == 0 {
                    *c = 1;
                }
            }
        }
        if ctl.stop.load(Ordering::Acquire) {
            return;
        }
        let want = ctl.want.lock().unwrap().clone();
        let gap = Duration::from_micros(1_000_000 / want.fps.max(1) as u64);
        let since = last_at.elapsed();
        if since < gap {
            let c = ctl.credit.lock().unwrap();
            let _ = ctl.wake.wait_timeout(c, gap - since).unwrap();
            continue; // 重新检查停止、额度和设置
        }
        last_at = Instant::now();
        let Some(d) = display_of() else { return };
        let (cx, cy) = cursor();
        let cur = d.contains(cx, cy).then(|| [(cx - d.x) as f32 / d.width.max(1) as f32, (cy - d.y) as f32 / d.height.max(1) as f32]);
        let shot = match screen.capture(&d, want.region) {
            Ok(s) if s.w > 0 && s.h > 0 => {
                fails = 0;
                s
            }
            Ok(_) | Err(_) => {
                fails += 1;
                if fails > 50 {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let (w, h, px) = fit(&shot, want.max_w, want.max_h);
        let force = ctl.force.swap(false, Ordering::AcqRel);
        let print = fingerprint(&px, w, h) ^ cur.map(|c| ((c[0] * 4096.0) as u64) << 20 | (c[1] * 4096.0) as u64).unwrap_or(1);
        if !force && print == last_print {
            continue;
        }
        last_print = print;
        let jpeg = encode_jpeg(&px, w, h, if w * h > 1_500_000 { 70 } else { 75 });
        {
            let mut c = ctl.credit.lock().unwrap();
            *c = c.saturating_sub(1);
        }
        seq = seq.wrapping_add(1);
        if !send(Frame { seq, w, h, region: want.region, cursor: cur, jpeg }) {
            return;
        }
    }
}

/// 按比例缩到 max_w × max_h 以内（不放大）。缩小用 2×2 取平均的取样，便宜、不太糊也不太闪。
pub fn fit(s: &Shot, max_w: u32, max_h: u32) -> (u32, u32, std::borrow::Cow<'_, [u8]>) {
    let k = (max_w as f64 / s.w as f64).min(max_h as f64 / s.h as f64);
    if k >= 1.0 {
        return (s.w, s.h, std::borrow::Cow::Borrowed(&s.rgba));
    }
    let w = ((s.w as f64 * k).round() as u32).max(1);
    let h = ((s.h as f64 * k).round() as u32).max(1);
    let mut out = vec![0u8; (w * h * 4) as usize];
    let (sw, sh) = (s.w as usize, s.h as usize);
    let stride = sw * 4;
    // 定点数：16 位小数
    let step_x = ((s.w as u64) << 16) / w as u64;
    let step_y = ((s.h as u64) << 16) / h as u64;
    for ty in 0..h as usize {
        let sy = (((ty as u64 * step_y) + step_y / 2) >> 16) as usize;
        let y0 = sy.min(sh - 1);
        let y1 = (sy + 1).min(sh - 1);
        let r0 = &s.rgba[y0 * stride..y0 * stride + stride];
        let r1 = &s.rgba[y1 * stride..y1 * stride + stride];
        let o = &mut out[ty * w as usize * 4..(ty + 1) * w as usize * 4];
        for tx in 0..w as usize {
            let sx = (((tx as u64 * step_x) + step_x / 2) >> 16) as usize;
            let x0 = sx.min(sw - 1) * 4;
            let x1 = (sx + 1).min(sw - 1) * 4;
            for c in 0..4 {
                let v = r0[x0 + c] as u16 + r0[x1 + c] as u16 + r1[x0 + c] as u16 + r1[x1 + c] as u16;
                o[tx * 4 + c] = ((v + 2) >> 2) as u8;
            }
        }
    }
    (w, h, std::borrow::Cow::Owned(out))
}

/// 画面指纹：均匀取约 4000 个点。用来判断「画面没变就不发」。
pub fn fingerprint(px: &[u8], w: u32, h: u32) -> u64 {
    let n = (w as usize * h as usize).max(1);
    let step = (n / 4099).max(1);
    let mut hsh: u64 = 0xcbf29ce484222325;
    let mut i = 0;
    while i < n {
        let p = &px[i * 4..i * 4 + 3];
        for &b in p {
            hsh ^= b as u64;
            hsh = hsh.wrapping_mul(0x100000001b3);
        }
        i += step;
    }
    hsh ^ ((w as u64) << 48) ^ ((h as u64) << 32)
}

pub fn encode_jpeg(px: &[u8], w: u32, h: u32, quality: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h / 6) as usize);
    let enc = jpeg_encoder::Encoder::new(&mut out, quality);
    if enc.encode(px, w.min(65535) as u16, h.min(65535) as u16, jpeg_encoder::ColorType::Rgba).is_err() {
        out.clear();
    }
    out
}

/// 当前平台的截屏实现
pub fn native() -> Arc<dyn Screen> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    return Arc::new(sys::Sys::default());
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    return Arc::new(Synthetic::default());
}

/// 不支持截屏的平台（Linux 测试节点）用这个：生成一张会动的测试图，方便端到端测试
#[derive(Default)]
pub struct Synthetic {
    pub t0: std::sync::OnceLock<Instant>,
}

impl Screen for Synthetic {
    fn permitted(&self, _prompt: bool) -> bool {
        true
    }
    fn capture(&self, d: &Display, region: Option<[f32; 4]>) -> Result<Shot, String> {
        let t = self.t0.get_or_init(Instant::now).elapsed().as_millis() as u32 / 100;
        let r = region.unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let (fw, fh) = (d.width.clamp(1, 1920), d.height.clamp(1, 1200));
        let (w, h) = (((fw as f32 * r[2]) as u32).max(1), ((fh as f32 * r[3]) as u32).max(1));
        let (ox, oy) = ((fw as f32 * r[0]) as u32, (fh as f32 * r[1]) as u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let bar = t * 8 % fw;
        for y in 0..h {
            for x in 0..w {
                let (gx, gy) = (x + ox, y + oy);
                let i = ((y * w + x) * 4) as usize;
                let on = gx >= bar && gx < bar + 24;
                rgba[i] = if on { 255 } else { (gx * 255 / fw) as u8 };
                rgba[i + 1] = if on { 255 } else { (gy * 255 / fh) as u8 };
                rgba[i + 2] = if (gx / 64 + gy / 64) % 2 == 0 { 90 } else { 160 };
                rgba[i + 3] = 255;
            }
        }
        Ok(Shot { w, h, rgba })
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod sys {
    use super::*;
    use xcap::Monitor;

    #[derive(Default)]
    pub struct Sys {
        monitors: Mutex<Vec<Monitor>>,
    }

    // xcap 的 Monitor 只是系统屏幕的编号/句柄
    unsafe impl Send for Sys {}
    unsafe impl Sync for Sys {}

    #[cfg(target_os = "macos")]
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }

    fn matches(m: &Monitor, d: &Display) -> bool {
        #[cfg(target_os = "macos")]
        if let (Ok(id), Ok(want)) = (m.id(), d.id.parse::<u32>()) {
            return id == want;
        }
        #[cfg(target_os = "windows")]
        if let Ok(n) = m.name() {
            if n.trim_start_matches(r"\\.\").eq_ignore_ascii_case(&d.id) {
                return true;
            }
        }
        m.x().ok() == Some(d.x) && m.y().ok() == Some(d.y)
    }

    impl Sys {
        fn find(&self, d: &Display) -> Result<Monitor, String> {
            let mut ms = self.monitors.lock().unwrap();
            if let Some(m) = ms.iter().find(|m| matches(m, d)) {
                return Ok(m.clone());
            }
            *ms = Monitor::all().map_err(|e| e.to_string())?;
            ms.iter().find(|m| matches(m, d)).cloned().ok_or_else(|| "找不到这块屏".to_string())
        }
    }

    impl Screen for Sys {
        fn permitted(&self, prompt: bool) -> bool {
            #[cfg(target_os = "macos")]
            unsafe {
                if CGPreflightScreenCaptureAccess() {
                    return true;
                }
                return prompt && CGRequestScreenCaptureAccess();
            }
            #[cfg(target_os = "windows")]
            {
                let _ = prompt;
                true
            }
        }

        fn capture(&self, d: &Display, region: Option<[f32; 4]>) -> Result<Shot, String> {
            let m = self.find(d)?;
            let img = match region {
                None => m.capture_image(),
                Some(r) => {
                    // xcap 的区域单位和 Monitor 的宽高一致（Mac 点，Windows 像素），相对这块屏的左上角
                    let (mw, mh) = (m.width().map_err(|e| e.to_string())?, m.height().map_err(|e| e.to_string())?);
                    let x = ((r[0] * mw as f32) as u32).min(mw - 1);
                    let y = ((r[1] * mh as f32) as u32).min(mh - 1);
                    let w = ((r[2] * mw as f32).ceil() as u32).clamp(1, mw - x);
                    let h = ((r[3] * mh as f32).ceil() as u32).clamp(1, mh - y);
                    m.capture_region(x, y, w, h)
                }
            };
            if img.is_err() {
                // 屏幕可能换了（插拔），下次重新找
                self.monitors.lock().unwrap().clear();
            }
            let img = img.map_err(|e| e.to_string())?;
            let (w, h) = img.dimensions();
            Ok(Shot { w, h, rgba: img.into_raw() })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disp() -> Display {
        Display { id: "1".into(), name: "1".into(), width: 1600, height: 1000, x: 0, y: 0, physical_mm: [0, 0], scale: 1.0 }
    }

    #[test]
    fn fit_keeps_aspect_and_never_upscales() {
        let s = Synthetic::default().capture(&disp(), None).unwrap();
        let (w, h, px) = fit(&s, 400, 400);
        assert_eq!((w, h), (400, 250));
        assert_eq!(px.len(), 400 * 250 * 4);
        let (w, h, _) = fit(&s, 4000, 4000);
        assert_eq!((w, h), (1600, 1000));
        let j = encode_jpeg(&px, w.min(400), 250, 75);
        assert!(j.starts_with(&[0xFF, 0xD8]));
    }

    #[test]
    fn region_is_sanitized() {
        let w = Want { max_w: 1, max_h: 99999, fps: 0, region: Some([0.5, 0.5, 2.0, 0.25]) }.sane();
        assert_eq!((w.max_w, w.max_h, w.fps), (16, 4320, 1));
        assert_eq!(w.region, Some([0.5, 0.5, 0.5, 0.25]));
        assert_eq!(Want { max_w: 100, max_h: 100, fps: 5, region: Some([0.0, 0.0, 1.0, 1.0]) }.sane().region, None);
    }

    #[test]
    fn stream_respects_credits_and_stops() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        let s = Stream::start(
            Arc::new(Synthetic::default()),
            Want { max_w: 320, max_h: 200, fps: 60, region: None },
            Box::new(|| Some(disp())),
            Box::new(|| (10, 10)),
            Box::new(move |f| {
                g.lock().unwrap().push(f);
                true
            }),
        );
        std::thread::sleep(Duration::from_millis(400));
        // 没确认：最多发出额度那么多帧
        assert_eq!(got.lock().unwrap().len(), CREDITS as usize);
        for _ in 0..3 {
            s.ack();
            std::thread::sleep(Duration::from_millis(150));
        }
        let n = got.lock().unwrap().len();
        assert!(n > CREDITS as usize, "确认后应继续发：{n}");
        let f = got.lock().unwrap()[0].clone();
        assert_eq!((f.w, f.h), (320, 200));
        assert_eq!(f.cursor, Some([10.0 / 1600.0, 10.0 / 1000.0]));
        drop(s);
        std::thread::sleep(Duration::from_millis(100));
        let n2 = got.lock().unwrap().len();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(got.lock().unwrap().len(), n2);
    }
}
