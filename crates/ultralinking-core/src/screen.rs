//! 看屏：采集本机某块屏的画面，缩到对方要的大小，压成 JPEG，按对方的节奏一帧一帧发出去。
//!
//! 第一版刻意简单、能在三台电脑上直接跑：系统截屏（Mac CoreGraphics / Windows GDI）直接按要的大小出图 + 纯 Rust JPEG。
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

/// 一张截图：每像素 4 字节，紧密排列；bgra=true 时是 BGRA（系统原生），否则 RGBA
pub struct Shot {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
    pub bgra: bool,
}

/// 系统截屏能力
pub trait Screen: Send + Sync + 'static {
    /// 有没有截屏权限（Mac：屏幕录制）。prompt=true 时请求（Mac 第一次会弹系统授权框）
    fn permitted(&self, prompt: bool) -> bool;
    /// 截 display 的 region（相对这块屏的 0..1：x, y, w, h；None = 整块），并缩到 max_w × max_h 以内。
    /// 实现应该让系统直接按目标大小出图（缩略图不碰全分辨率像素），这是总览流畅的关键。
    fn capture(&self, display: &Display, region: Option<[f32; 4]>, max_w: u32, max_h: u32) -> Result<Shot, String>;
}

/// 对方想要什么样的画面
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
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
    pub(crate) fn sane(mut self) -> Want {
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

/// 同时在路上的帧数。截屏、编码、传输、对方解码是流水线，额度太少时每一段都在等别的段（实测 2 只有约 7 帧/秒）
const CREDITS: u32 = 4;

/// 一路画面的运行数据，给 `ultralinking stats` 看（单位毫秒；均值是指数平滑）
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamStats {
    pub label: String,
    pub want: Want,
    pub sent: u64,
    /// 画面没变、没发的次数
    pub unchanged: u64,
    pub size: [u32; 2],
    pub capture_ms: f32,
    pub encode_ms: f32,
    pub kb: f32,
    /// 发出到对方确认收下（含传输和对方解码、画上去）
    pub ack_ms: f32,
    /// 最近两秒实际发出的帧率
    pub fps: f32,
    pub in_flight: u32,
}

#[derive(Default)]
struct Meter {
    st: StreamStats,
    sent_at: std::collections::VecDeque<Instant>,
    recent: std::collections::VecDeque<Instant>,
}

fn ewma(old: f32, new: f32, first: bool) -> f32 {
    if first { new } else { old * 0.8 + new * 0.2 }
}

struct Ctl {
    want: Mutex<Want>,
    credit: Mutex<u32>,
    wake: Condvar,
    stop: AtomicBool,
    /// 要求下一帧不管变没变都发（换了区域、刚开始）
    force: AtomicBool,
    /// 线程已经结束（屏幕拔了、截屏一直失败、对方不在了）
    done: AtomicBool,
    meter: Mutex<Meter>,
}

/// 所有正在发的画面，给统计用
static LIVE: Mutex<Vec<std::sync::Weak<Ctl>>> = Mutex::new(Vec::new());

/// 现在每一路画面的运行数据
pub fn stats() -> Vec<StreamStats> {
    let mut l = LIVE.lock().unwrap();
    l.retain(|w| w.upgrade().is_some_and(|c| !c.done.load(Ordering::Acquire)));
    l.iter()
        .filter_map(|w| w.upgrade())
        .map(|c| {
            let mut st = c.meter.lock().unwrap().st.clone();
            st.want = c.want.lock().unwrap().clone();
            st.in_flight = CREDITS.saturating_sub(*c.credit.lock().unwrap());
            st
        })
        .collect()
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
            meter: Mutex::new(Meter::default()),
        });
        LIVE.lock().unwrap().push(Arc::downgrade(&ctl));
        // 截屏和编码分两个线程：编码这一帧时已经在截下一帧
        let (tx, rx) = std::sync::mpsc::sync_channel::<Raw>(1);
        let c = ctl.clone();
        std::thread::Builder::new()
            .name("ulpc-screen".into())
            .spawn(move || {
                run(c.clone(), screen, display_of, cursor, tx);
                c.done.store(true, Ordering::Release);
            })
            .expect("开截屏线程失败");
        let c = ctl.clone();
        std::thread::Builder::new()
            .name("ulpc-encode".into())
            .spawn(move || {
                encode_loop(c.clone(), rx, send);
                c.done.store(true, Ordering::Release);
                c.stop.store(true, Ordering::Release);
                c.wake.notify_all();
            })
            .expect("开编码线程失败");
        Stream { ctl }
    }

    /// 统计里显示的名字（谁在看哪块屏）
    pub fn set_label(&self, label: &str) {
        self.ctl.meter.lock().unwrap().st.label = label.to_string();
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
        {
            let mut m = self.ctl.meter.lock().unwrap();
            if let Some(t) = m.sent_at.pop_front() {
                let first = m.st.ack_ms == 0.0;
                m.st.ack_ms = ewma(m.st.ack_ms, t.elapsed().as_secs_f32() * 1000.0, first);
            }
        }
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

/// 截好、缩好、还没编码的一帧
struct Raw {
    w: u32,
    h: u32,
    px: Vec<u8>,
    bgra: bool,
    region: Option<[f32; 4]>,
    cursor: Option<[f32; 2]>,
}

fn run(
    ctl: Arc<Ctl>,
    screen: Arc<dyn Screen>,
    display_of: Box<dyn Fn() -> Option<Display> + Send>,
    cursor: Box<dyn Fn() -> (i32, i32) + Send>,
    out: std::sync::mpsc::SyncSender<Raw>,
) {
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
                    ctl.meter.lock().unwrap().sent_at.clear();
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
        let t0 = Instant::now();
        let shot = match screen.capture(&d, want.region, want.max_w, want.max_h) {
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
        let bgra = shot.bgra;
        let (w, h, px) = fit(&shot, want.max_w, want.max_h);
        let grabbed = t0.elapsed().as_secs_f32() * 1000.0;
        let force = ctl.force.swap(false, Ordering::AcqRel);
        let print = fingerprint(&px, w, h) ^ cur.map(|c| ((c[0] * 4096.0) as u64) << 20 | (c[1] * 4096.0) as u64).unwrap_or(1);
        {
            let mut m = ctl.meter.lock().unwrap();
            let first = m.st.sent == 0 && m.st.unchanged == 0;
            m.st.capture_ms = ewma(m.st.capture_ms, grabbed, first);
            if !force && print == last_print {
                m.st.unchanged += 1;
                continue;
            }
        }
        last_print = print;
        {
            let mut c = ctl.credit.lock().unwrap();
            *c = c.saturating_sub(1);
        }
        let px = match px {
            std::borrow::Cow::Owned(v) => v,
            std::borrow::Cow::Borrowed(_) => shot.px,
        };
        if out.send(Raw { w, h, px, bgra, region: want.region, cursor: cur }).is_err() {
            return;
        }
    }
}

fn encode_loop(ctl: Arc<Ctl>, rx: std::sync::mpsc::Receiver<Raw>, send: Box<dyn Fn(Frame) -> bool + Send>) {
    let mut seq = 0u32;
    while let Ok(r) = rx.recv() {
        if ctl.stop.load(Ordering::Acquire) {
            return;
        }
        let t0 = Instant::now();
        let jpeg = encode_jpeg(&r.px, r.w, r.h, if r.w * r.h > 1_500_000 { 70 } else { 75 }, r.bgra);
        {
            let mut m = ctl.meter.lock().unwrap();
            let first = m.st.sent == 0;
            let now = Instant::now();
            m.st.encode_ms = ewma(m.st.encode_ms, t0.elapsed().as_secs_f32() * 1000.0, first);
            m.st.kb = ewma(m.st.kb, jpeg.len() as f32 / 1024.0, first);
            m.st.sent += 1;
            m.st.size = [r.w, r.h];
            m.sent_at.push_back(now);
            while m.sent_at.len() > CREDITS as usize {
                m.sent_at.pop_front();
            }
            m.recent.push_back(now);
            while m.recent.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(2)) {
                m.recent.pop_front();
            }
            m.st.fps = m.recent.len() as f32 / 2.0;
        }
        seq = seq.wrapping_add(1);
        if !send(Frame { seq, w: r.w, h: r.h, region: r.region, cursor: r.cursor, jpeg }) {
            return;
        }
    }
}

/// 按比例缩到 max_w × max_h 以内（不放大）。缩小用 2×2 取平均的取样，便宜、不太糊也不太闪。
pub fn fit(s: &Shot, max_w: u32, max_h: u32) -> (u32, u32, std::borrow::Cow<'_, [u8]>) {
    let k = (max_w as f64 / s.w as f64).min(max_h as f64 / s.h as f64);
    if k >= 1.0 {
        return (s.w, s.h, std::borrow::Cow::Borrowed(&s.px));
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
        let r0 = &s.px[y0 * stride..y0 * stride + stride];
        let r1 = &s.px[y1 * stride..y1 * stride + stride];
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

pub fn encode_jpeg(px: &[u8], w: u32, h: u32, quality: u8, bgra: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h / 6) as usize);
    let enc = jpeg_encoder::Encoder::new(&mut out, quality);
    let ct = if bgra { jpeg_encoder::ColorType::Bgra } else { jpeg_encoder::ColorType::Rgba };
    if enc.encode(px, w.min(65535) as u16, h.min(65535) as u16, ct).is_err() {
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
    fn capture(&self, d: &Display, region: Option<[f32; 4]>, _max_w: u32, _max_h: u32) -> Result<Shot, String> {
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
        Ok(Shot { w, h, px: rgba, bgra: false })
    }
}

#[cfg(target_os = "windows")]
mod sys {
    //! Windows：优先用 DXGI 桌面复制（GPU 给出整块屏；画面没变时不用再拷），裁出要的部分、缩到目标大小。
    //! 实测 GDI StretchBlt 在 LexZeon（ARM64）上抓一张要 66–86 ms，只能到十几帧；桌面复制一般几毫秒。
    //! 桌面复制用不了时（远程桌面、UAC 安全桌面、显卡驱动不支持、屏幕旋转）退回 GDI。
    use super::*;

    #[derive(Default)]
    pub struct Sys {
        dup: Mutex<super::dxgi::Dups>,
    }

    impl Screen for Sys {
        fn permitted(&self, _prompt: bool) -> bool {
            true
        }

        fn capture(&self, d: &Display, region: Option<[f32; 4]>, max_w: u32, max_h: u32) -> Result<Shot, String> {
            if let Some(shot) = self.dup.lock().unwrap().capture(d, region, max_w, max_h) {
                return Ok(shot);
            }
            Gdi.capture(d, region, max_w, max_h)
        }
    }

    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, SRCCOPY,
    };

    /// GDI：直接按目标大小截（StretchBlt + HALFTONE）
    struct Gdi;

    impl Gdi {
        fn capture(&self, d: &Display, region: Option<[f32; 4]>, max_w: u32, max_h: u32) -> Result<Shot, String> {
            let r = region.unwrap_or([0.0, 0.0, 1.0, 1.0]);
            let sx = d.x + (r[0] * d.width as f32) as i32;
            let sy = d.y + (r[1] * d.height as f32) as i32;
            let sw = ((r[2] * d.width as f32).round() as i32).max(1);
            let sh = ((r[3] * d.height as f32).round() as i32).max(1);
            let (w, h) = target(sw as u32, sh as u32, max_w, max_h);
            unsafe {
                let screen = GetDC(std::ptr::null_mut());
                if screen.is_null() {
                    return Err("GetDC".into());
                }
                let mem = CreateCompatibleDC(screen);
                let mut bmi: BITMAPINFO = std::mem::zeroed();
                bmi.bmiHeader = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // 自上而下
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..std::mem::zeroed()
                };
                let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
                let dib = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
                if dib.is_null() || bits.is_null() {
                    DeleteDC(mem);
                    ReleaseDC(std::ptr::null_mut(), screen);
                    return Err("CreateDIBSection".into());
                }
                let old = SelectObject(mem, dib);
                let ok = if (w as i32, h as i32) == (sw, sh) {
                    StretchBlt(mem, 0, 0, w as i32, h as i32, screen, sx, sy, sw, sh, SRCCOPY)
                } else {
                    SetStretchBltMode(mem, HALFTONE as _);
                    SetBrushOrgEx(mem, 0, 0, std::ptr::null_mut());
                    StretchBlt(mem, 0, 0, w as i32, h as i32, screen, sx, sy, sw, sh, SRCCOPY)
                };
                let n = (w * h * 4) as usize;
                let mut px = std::slice::from_raw_parts(bits as *const u8, n).to_vec();
                SelectObject(mem, old);
                DeleteObject(dib);
                DeleteDC(mem);
                ReleaseDC(std::ptr::null_mut(), screen);
                if ok == 0 {
                    return Err("StretchBlt".into());
                }
                for a in px.iter_mut().skip(3).step_by(4) {
                    *a = 255;
                }
                Ok(Shot { w, h, px, bgra: true })
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod sys {
    //! Mac：CoreGraphics 截屏后直接画进目标大小的位图（GPU 缩放），缩略图不碰全分辨率像素。
    use super::*;
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
        fn CGWindowListCreateImage(rect: CGRect, list: u32, window: u32, opts: u32) -> *mut c_void;
        fn CGImageGetWidth(img: *mut c_void) -> usize;
        fn CGImageGetHeight(img: *mut c_void) -> usize;
        fn CGImageRelease(img: *mut c_void);
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(cs: *mut c_void);
        fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bpc: usize, bpr: usize, cs: *mut c_void, info: u32) -> *mut c_void;
        fn CGContextSetInterpolationQuality(ctx: *mut c_void, q: i32);
        fn CGContextDrawImage(ctx: *mut c_void, rect: CGRect, img: *mut c_void);
        fn CGContextRelease(ctx: *mut c_void);
    }

    const ON_SCREEN_ONLY: u32 = 1;
    const IMAGE_BEST: u32 = 1 << 3;
    const IMAGE_NOMINAL: u32 = 1 << 4;
    /// kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little = BGRA
    const BGRA: u32 = 2 | (2 << 12);
    const INTERP_MEDIUM: i32 = 4;

    #[derive(Default)]
    pub struct Sys;

    impl Screen for Sys {
        fn permitted(&self, prompt: bool) -> bool {
            unsafe {
                if CGPreflightScreenCaptureAccess() {
                    return true;
                }
                prompt && CGRequestScreenCaptureAccess()
            }
        }

        fn capture(&self, d: &Display, region: Option<[f32; 4]>, max_w: u32, max_h: u32) -> Result<Shot, String> {
            let r = region.unwrap_or([0.0, 0.0, 1.0, 1.0]);
            let rect = CGRect {
                origin: CGPoint { x: d.x as f64 + r[0] as f64 * d.width as f64, y: d.y as f64 + r[1] as f64 * d.height as f64 },
                size: CGSize { width: (r[2] as f64 * d.width as f64).max(1.0), height: (r[3] as f64 * d.height as f64).max(1.0) },
            };
            // 缩略图要的像素不超过「点」的大小时，让系统按点截（Retina 屏少截 3/4 的像素）
            let pts = (rect.size.width as u32, rect.size.height as u32);
            let small = max_w <= pts.0 && max_h <= pts.1;
            unsafe {
                let img = CGWindowListCreateImage(rect, ON_SCREEN_ONLY, 0, if small { IMAGE_NOMINAL } else { IMAGE_BEST });
                if img.is_null() {
                    return Err("截屏失败".into());
                }
                let (iw, ih) = (CGImageGetWidth(img) as u32, CGImageGetHeight(img) as u32);
                let (w, h) = target(iw.max(1), ih.max(1), max_w, max_h);
                let mut px = vec![0u8; (w * h * 4) as usize];
                let cs = CGColorSpaceCreateDeviceRGB();
                let ctx = CGBitmapContextCreate(px.as_mut_ptr() as *mut c_void, w as usize, h as usize, 8, (w * 4) as usize, cs, BGRA);
                if ctx.is_null() {
                    CGColorSpaceRelease(cs);
                    CGImageRelease(img);
                    return Err("位图创建失败".into());
                }
                CGContextSetInterpolationQuality(ctx, INTERP_MEDIUM);
                CGContextDrawImage(ctx, CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w as f64, height: h as f64 } }, img);
                CGContextRelease(ctx);
                CGColorSpaceRelease(cs);
                CGImageRelease(img);
                Ok(Shot { w, h, px, bgra: true })
            }
        }
    }
}

/// 从一大张 BGRA 里裁出 (x, y, w, h) 像素这一块并缩到 tw × th：每个目标像素取它覆盖范围内 2×2 个点平均，
/// 缩得很小时也不太闪，比逐点取样清楚，比整块平均便宜得多。
pub fn crop_scale(src: &[u8], stride: usize, rect: (u32, u32, u32, u32), tw: u32, th: u32) -> Vec<u8> {
    let (rx, ry, rw, rh) = rect;
    let mut out = vec![0u8; (tw * th * 4) as usize];
    if tw == rw && th == rh {
        for y in 0..th as usize {
            let s = (ry as usize + y) * stride + rx as usize * 4;
            out[y * tw as usize * 4..(y + 1) * tw as usize * 4].copy_from_slice(&src[s..s + tw as usize * 4]);
        }
        return out;
    }
    // 定点数：16 位小数。每个目标像素在源里覆盖 step 宽，取 1/4 和 3/4 处两个点
    let step_x = ((rw as u64) << 16) / tw as u64;
    let step_y = ((rh as u64) << 16) / th as u64;
    let xs: Vec<(usize, usize)> = (0..tw as u64)
        .map(|t| {
            let a = ((t * step_x + step_x / 4) >> 16).min(rw as u64 - 1) as usize;
            let b = ((t * step_x + step_x * 3 / 4) >> 16).min(rw as u64 - 1) as usize;
            ((rx as usize + a) * 4, (rx as usize + b) * 4)
        })
        .collect();
    for ty in 0..th as u64 {
        let a = ((ty * step_y + step_y / 4) >> 16).min(rh as u64 - 1) as usize + ry as usize;
        let b = ((ty * step_y + step_y * 3 / 4) >> 16).min(rh as u64 - 1) as usize + ry as usize;
        let r0 = &src[a * stride..];
        let r1 = &src[b * stride..];
        let o = &mut out[ty as usize * tw as usize * 4..(ty as usize + 1) * tw as usize * 4];
        for (tx, &(x0, x1)) in xs.iter().enumerate() {
            for c in 0..3 {
                let v = r0[x0 + c] as u16 + r0[x1 + c] as u16 + r1[x0 + c] as u16 + r1[x1 + c] as u16;
                o[tx * 4 + c] = ((v + 2) >> 2) as u8;
            }
            o[tx * 4 + 3] = 255;
        }
    }
    out
}

#[cfg(target_os = "windows")]
mod dxgi {
    //! DXGI 桌面复制：每块屏一个 IDXGIOutputDuplication。画面有变化时 GPU 把整块屏拷到一张可读的纹理，
    //! 我们再拷到内存里留着；没变化时直接用上次那张，不碰 GPU。
    use super::{crop_scale, target, Display, Shot};
    use windows::core::Interface;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;

    struct Dup {
        /// 这块屏在系统桌面上的位置（物理像素）
        rect: (i32, i32, i32, i32),
        ctx: ID3D11DeviceContext,
        dev: ID3D11Device,
        dup: IDXGIOutputDuplication,
        staging: Option<ID3D11Texture2D>,
        /// 最近一张整屏 BGRA
        px: Vec<u8>,
        w: u32,
        h: u32,
        have: bool,
        /// 还没拿到首帧时试过几次（每次最多等 100 ms，试几次后不再等）
        tries: u8,
    }

    #[derive(Default)]
    pub struct Dups {
        list: Vec<Dup>,
        /// 建立失败后过一会儿再试（远程桌面、安全桌面时会一直失败，别每帧都试）
        retry_at: Option<std::time::Instant>,
    }

    // D3D 对象只在拿着 Mutex 时使用
    unsafe impl Send for Dups {}

    impl Dups {
        pub fn capture(&mut self, d: &Display, region: Option<[f32; 4]>, max_w: u32, max_h: u32) -> Option<Shot> {
            if self.retry_at.is_some_and(|t| t > std::time::Instant::now()) {
                return None;
            }
            let i = match self.find(d) {
                Some(i) => i,
                None => {
                    self.list.clear();
                    if let Err(e) = self.open_all() {
                        log::debug!("桌面复制不可用，改用 GDI：{e}");
                        self.retry_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(5));
                        return None;
                    }
                    self.find(d)?
                }
            };
            match self.list[i].grab() {
                Ok(()) => {}
                Err(e) => {
                    // 访问丢失（切换分辨率、全屏游戏、锁屏）：下次重建
                    log::debug!("桌面复制出错：{e}");
                    self.list.remove(i);
                    self.retry_at = Some(std::time::Instant::now() + std::time::Duration::from_millis(500));
                    return None;
                }
            }
            let u = &self.list[i];
            if !u.have {
                return None;
            }
            let r = region.unwrap_or([0.0, 0.0, 1.0, 1.0]);
            let rx = ((r[0] * u.w as f32) as u32).min(u.w - 1);
            let ry = ((r[1] * u.h as f32) as u32).min(u.h - 1);
            let rw = ((r[2] * u.w as f32).round() as u32).clamp(1, u.w - rx);
            let rh = ((r[3] * u.h as f32).round() as u32).clamp(1, u.h - ry);
            let (tw, th) = target(rw, rh, max_w, max_h);
            let px = crop_scale(&u.px, u.w as usize * 4, (rx, ry, rw, rh), tw, th);
            Some(Shot { w: tw, h: th, px, bgra: true })
        }

        fn find(&self, d: &Display) -> Option<usize> {
            let (cx, cy) = (d.x + d.width as i32 / 2, d.y + d.height as i32 / 2);
            self.list.iter().position(|u| cx >= u.rect.0 && cy >= u.rect.1 && cx < u.rect.2 && cy < u.rect.3)
        }

        fn open_all(&mut self) -> windows::core::Result<()> {
            unsafe {
                let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
                let mut ai = 0;
                while let Ok(adapter) = factory.EnumAdapters1(ai) {
                    ai += 1;
                    let mut oi = 0;
                    let mut dev_ctx: Option<(ID3D11Device, ID3D11DeviceContext)> = None;
                    while let Ok(output) = adapter.EnumOutputs(oi) {
                        oi += 1;
                        let desc = output.GetDesc()?;
                        if !desc.AttachedToDesktop.as_bool() || desc.Rotation.0 > 1 {
                            continue; // 旋转过的屏交给 GDI
                        }
                        if dev_ctx.is_none() {
                            let mut dev = None;
                            let mut ctx = None;
                            D3D11CreateDevice(
                                &adapter,
                                D3D_DRIVER_TYPE_UNKNOWN,
                                HMODULE::default(),
                                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                                None,
                                D3D11_SDK_VERSION,
                                Some(&mut dev),
                                None,
                                Some(&mut ctx),
                            )?;
                            dev_ctx = Some((dev.unwrap(), ctx.unwrap()));
                        }
                        let (dev, ctx) = dev_ctx.clone().unwrap();
                        let o1: IDXGIOutput1 = output.cast()?;
                        let dup = match o1.DuplicateOutput(&dev) {
                            Ok(d) => d,
                            Err(e) => {
                                log::debug!("这块屏不能桌面复制：{e}");
                                continue;
                            }
                        };
                        let c = desc.DesktopCoordinates;
                        self.list.push(Dup { rect: (c.left, c.top, c.right, c.bottom), ctx, dev, dup, staging: None, px: Vec::new(), w: 0, h: 0, have: false, tries: 0 });
                    }
                }
            }
            if self.list.is_empty() {
                return Err(windows::core::Error::from_hresult(DXGI_ERROR_NOT_FOUND));
            }
            Ok(())
        }
    }

    impl Dup {
        /// 有新画面就更新 px；没有就保留上一张
        fn grab(&mut self) -> windows::core::Result<()> {
            unsafe {
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut res: Option<IDXGIResource> = None;
                // 第一次多等一会儿拿到首帧；之后不等，没变化就用旧的
                let wait = if self.have || self.tries >= 3 { 0 } else { 100 };
                if !self.have {
                    self.tries = self.tries.saturating_add(1);
                }
                match self.dup.AcquireNextFrame(wait, &mut info, &mut res) {
                    Ok(()) => {}
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(()),
                    Err(e) => return Err(e),
                }
                let out = (|| -> windows::core::Result<()> {
                    if info.LastPresentTime == 0 {
                        // 只有光标动了；还没有首帧时这张纹理可能是全黑的，别拿来用（这次退回 GDI）
                        return Ok(());
                    }
                    let tex: ID3D11Texture2D = res.as_ref().unwrap().cast()?;
                    let mut td = D3D11_TEXTURE2D_DESC::default();
                    tex.GetDesc(&mut td);
                    if self.staging.is_none() || self.w != td.Width || self.h != td.Height {
                        let sd = D3D11_TEXTURE2D_DESC {
                            Width: td.Width,
                            Height: td.Height,
                            MipLevels: 1,
                            ArraySize: 1,
                            Format: td.Format,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Usage: D3D11_USAGE_STAGING,
                            BindFlags: 0,
                            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                            MiscFlags: 0,
                        };
                        let mut st = None;
                        self.dev.CreateTexture2D(&sd, None, Some(&mut st))?;
                        self.staging = st;
                        self.w = td.Width;
                        self.h = td.Height;
                        self.px = vec![0u8; (td.Width * td.Height * 4) as usize];
                    }
                    if td.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                        return Err(windows::core::Error::from_hresult(DXGI_ERROR_UNSUPPORTED));
                    }
                    let st = self.staging.as_ref().unwrap();
                    self.ctx.CopyResource(st, &tex);
                    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                    self.ctx.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
                    let row = self.w as usize * 4;
                    for y in 0..self.h as usize {
                        let s = std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), row);
                        self.px[y * row..(y + 1) * row].copy_from_slice(s);
                    }
                    self.ctx.Unmap(st, 0);
                    self.have = true;
                    Ok(())
                })();
                let _ = self.dup.ReleaseFrame();
                out
            }
        }
    }
}

/// 按比例缩到 max 以内（不放大）
pub fn target(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let k = (max_w as f64 / w as f64).min(max_h as f64 / h as f64).min(1.0);
    (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disp() -> Display {
        Display { id: "1".into(), name: "1".into(), width: 1600, height: 1000, x: 0, y: 0, physical_mm: [0, 0], scale: 1.0 }
    }

    #[test]
    fn fit_keeps_aspect_and_never_upscales() {
        let s = Synthetic::default().capture(&disp(), None, 9999, 9999).unwrap();
        let (w, h, px) = fit(&s, 400, 400);
        assert_eq!((w, h), (400, 250));
        assert_eq!(px.len(), 400 * 250 * 4);
        let (w, h, _) = fit(&s, 4000, 4000);
        assert_eq!((w, h), (1600, 1000));
        let j = encode_jpeg(&px, w.min(400), 250, 75, false);
        assert!(j.starts_with(&[0xFF, 0xD8]));
    }

    #[test]
    fn crop_scale_takes_the_right_part() {
        // 4×2：左半黑、右半白
        let mut src = vec![0u8; 4 * 2 * 4];
        for y in 0..2 { for x in 2..4 { for c in 0..3 { src[(y * 4 + x) * 4 + c] = 200; } } }
        let right = crop_scale(&src, 16, (2, 0, 2, 2), 2, 2);
        assert!(right.chunks(4).all(|p| p[0] == 200));
        let all = crop_scale(&src, 16, (0, 0, 4, 2), 2, 1);
        assert_eq!((all[0], all[4]), (0, 200));
        let big = crop_scale(&vec![7u8; 3000 * 2000 * 4], 3000 * 4, (500, 400, 2000, 1200), 640, 384);
        assert_eq!(big.len(), 640 * 384 * 4);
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
        std::thread::sleep(Duration::from_millis(1500));
        // 没确认：最多发出额度那么多帧
        assert_eq!(got.lock().unwrap().len(), CREDITS as usize);
        for _ in 0..3 {
            s.ack();
            std::thread::sleep(Duration::from_millis(300));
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
