//! Windows 剪贴板：CF_UNICODETEXT、"HTML Format"、"Rich Text Format"、"PNG"（+ CF_DIB）、CF_HDROP

use super::{cf_html_build, cf_html_parse, decode_png, dib_to_rgba, encode_png, rgba_to_dib, Board, Content, MAX_RICH, MAX_TEXT};
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HWND, POINT};
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows_sys::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub struct Win {
    /// 剪贴板的主人：一个看不见的消息窗口（不给主人的话，有的程序粘贴时会读不到我们放的内容）
    hwnd: HWND,
    html: u32,
    rtf: u32,
    png: u32,
    effect: u32,
}

// 只在剪贴板线程里用
unsafe impl Send for Win {}

impl Win {
    pub fn new() -> Result<Win, String> {
        unsafe {
            let class = wide("STATIC");
            let hwnd = CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null());
            let reg = |n: &str| RegisterClipboardFormatW(wide(n).as_ptr());
            Ok(Win { hwnd, html: reg("HTML Format"), rtf: reg("Rich Text Format"), png: reg("PNG"), effect: reg("Preferred DropEffect") })
        }
    }

    /// 剪贴板可能正被别的程序占着：重试一会儿
    fn open(&self) -> Result<Open, String> {
        for i in 0..20 {
            if unsafe { OpenClipboard(self.hwnd) } != 0 {
                return Ok(Open);
            }
            std::thread::sleep(std::time::Duration::from_millis(5 + i * 5));
        }
        Err("clipboardBusy".into())
    }
}

impl Drop for Win {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

/// 打开着的剪贴板，离开作用域就关
struct Open;

impl Drop for Open {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

unsafe fn bytes(fmt: u32, max: usize) -> Option<Vec<u8>> {
    if IsClipboardFormatAvailable(fmt) == 0 {
        return None;
    }
    let h = GetClipboardData(fmt);
    if h.is_null() {
        return None;
    }
    let n = GlobalSize(h);
    if n == 0 || n > max {
        return None;
    }
    let p = GlobalLock(h) as *const u8;
    if p.is_null() {
        return None;
    }
    let v = std::slice::from_raw_parts(p, n).to_vec();
    GlobalUnlock(h);
    Some(v)
}

unsafe fn put(fmt: u32, data: &[u8]) -> bool {
    let h = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1));
    if h.is_null() {
        return false;
    }
    let p = GlobalLock(h) as *mut u8;
    if p.is_null() {
        GlobalFree(h);
        return false;
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
    GlobalUnlock(h);
    if SetClipboardData(fmt, h as HANDLE).is_null() {
        GlobalFree(h);
        return false;
    }
    true // 成功后归系统所有
}

/// 以 0 结尾的字节（RTF、HTML）去掉结尾的 0
fn trim0(mut v: Vec<u8>) -> Vec<u8> {
    while v.last() == Some(&0) {
        v.pop();
    }
    v
}

impl Board for Win {
    fn seq(&mut self) -> u64 {
        unsafe { GetClipboardSequenceNumber() as u64 }
    }

    fn read(&mut self) -> Result<Content, String> {
        let _o = self.open()?;
        let mut c = Content::default();
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP as u32) != 0 {
                let h = GetClipboardData(CF_HDROP as u32) as HDROP;
                if !h.is_null() {
                    let n = DragQueryFileW(h, u32::MAX, std::ptr::null_mut(), 0);
                    for i in 0..n.min(10_000) {
                        let len = DragQueryFileW(h, i, std::ptr::null_mut(), 0) as usize;
                        let mut buf = vec![0u16; len + 1];
                        let got = DragQueryFileW(h, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
                        c.files.push(PathBuf::from(String::from_utf16_lossy(&buf[..got])));
                    }
                }
            }
            if let Some(b) = bytes(CF_UNICODETEXT as u32, MAX_TEXT * 2) {
                let w: Vec<u16> = b.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).take_while(|&u| u != 0).collect();
                c.text = Some(String::from_utf16_lossy(&w));
            }
            if c.files.is_empty() {
                if let Some(b) = bytes(self.html, MAX_RICH) {
                    c.html = cf_html_parse(&trim0(b));
                }
                if let Some(b) = bytes(self.rtf, MAX_RICH) {
                    c.rtf = Some(String::from_utf8_lossy(&trim0(b)).to_string());
                }
                // 图片：有 PNG 用 PNG（保留透明），否则把 DIB 转成 PNG
                if let Some(b) = bytes(self.png, 256 << 20) {
                    if super::png_size(&b).is_some() {
                        c.png = Some(b);
                    }
                }
                if c.png.is_none() {
                    let dib = bytes(CF_DIBV5 as u32, 512 << 20).or_else(|| bytes(CF_DIB as u32, 512 << 20));
                    if let Some((w, h, px)) = dib.as_deref().and_then(dib_to_rgba) {
                        let opaque = px.chunks_exact(4).all(|p| p[3] == 255);
                        c.png = encode_png(&px, w, h, false, opaque).ok();
                    }
                }
            }
        }
        Ok(c)
    }

    fn write(&mut self, c: &Content) -> Result<(), String> {
        // 图片先在打开剪贴板之前解好（解码可能要几百毫秒，别一直占着剪贴板）
        let dib = c.png.as_deref().and_then(|p| decode_png(p).ok()).map(|(w, h, px)| rgba_to_dib(w, h, &px));
        let _o = self.open()?;
        unsafe {
            if EmptyClipboard() == 0 {
                return Err("empty".into());
            }
            let mut ok = true;
            if let Some(t) = &c.text {
                let w: Vec<u8> = t.encode_utf16().chain(Some(0)).flat_map(|u| u.to_le_bytes()).collect();
                ok &= put(CF_UNICODETEXT as u32, &w);
            }
            if let Some(h) = &c.html {
                let mut b = cf_html_build(h);
                b.push(0);
                ok &= put(self.html, &b);
            }
            if let Some(r) = &c.rtf {
                let mut b = r.as_bytes().to_vec();
                b.push(0);
                ok &= put(self.rtf, &b);
            }
            if let Some(p) = &c.png {
                ok &= put(self.png, p);
            }
            if let Some(d) = &dib {
                ok &= put(CF_DIB as u32, d);
            }
            if !c.files.is_empty() {
                // DROPFILES + 宽字符路径，每个以 0 结尾，最后再一个 0
                let head = std::mem::size_of::<DROPFILES>();
                let mut b = vec![0u8; head];
                let df = DROPFILES { pFiles: head as u32, pt: POINT { x: 0, y: 0 }, fNC: 0, fWide: 1 };
                std::ptr::copy_nonoverlapping(&df as *const DROPFILES as *const u8, b.as_mut_ptr(), head);
                for f in &c.files {
                    for u in f.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)) {
                        b.extend(u.to_le_bytes());
                    }
                }
                b.extend([0, 0]);
                ok &= put(CF_HDROP as u32, &b);
                // 粘贴是「复制」不是「剪切」
                ok &= put(self.effect, &1u32.to_le_bytes());
            }
            if ok {
                Ok(())
            } else {
                Err("setClipboardData".into())
            }
        }
    }
}
