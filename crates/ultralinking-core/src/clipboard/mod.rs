//! 系统剪贴板：纯文字以外，还有带格式的文字（HTML、RTF）、图片（PNG）和复制的文件。
//!
//! 每个平台一份实现（Windows 剪贴板 API、macOS NSPasteboard），读写都一次带上所有格式：
//! 从 Word 复制的一段，对方粘贴到 Pages / 记事本 / 聊天框里，各自挑自己认识的格式。
//! 图片在线上一律是 PNG（Windows 的 DIB、Mac 的 TIFF 在本机转换）。
//!
//! 只在剪贴板线程里用（[`Board`] 不跨线程）。

use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[cfg(windows)]
mod win;
#[cfg(target_os = "macos")]
mod mac;

/// 剪贴板上的一份内容。都是可选的：只有图片、只有文字、文字带 HTML……
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Content {
    pub text: Option<String>,
    /// HTML 片段（Windows 读出来时已去掉 CF_HTML 的头）
    pub html: Option<String>,
    pub rtf: Option<String>,
    /// PNG 文件的字节
    pub png: Option<Vec<u8>>,
    /// 复制的文件和文件夹（Finder / 资源管理器里 ⌘C / Ctrl+C）
    pub files: Vec<PathBuf>,
}

impl Content {
    pub fn is_empty(&self) -> bool {
        self.text.is_none() && self.html.is_none() && self.rtf.is_none() && self.png.is_none() && self.files.is_empty()
    }

    /// 内容的指纹（同样的内容不重复发）。文件按路径算（内容由文件传输自己按指纹续传）
    pub fn sum(&self) -> u64 {
        let mut h = Sha256::new();
        let mut part = |tag: &[u8], b: Option<&[u8]>| {
            if let Some(b) = b {
                h.update(tag);
                h.update((b.len() as u64).to_le_bytes());
                h.update(b);
            }
        };
        part(b"t", self.text.as_deref().map(str::as_bytes));
        part(b"h", self.html.as_deref().map(str::as_bytes));
        part(b"r", self.rtf.as_deref().map(str::as_bytes));
        part(b"p", self.png.as_deref());
        for f in &self.files {
            part(b"f", Some(f.to_string_lossy().as_bytes()));
        }
        u64::from_le_bytes(h.finalize()[..8].try_into().unwrap())
    }

    /// 说给人听的一句：「图片 1920×1080」「3 个文件」「文字」
    pub fn kinds(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if !self.files.is_empty() {
            v.push("files");
        }
        if self.png.is_some() {
            v.push("image");
        }
        if self.html.is_some() {
            v.push("html");
        }
        if self.rtf.is_some() {
            v.push("rtf");
        }
        if self.text.is_some() {
            v.push("text");
        }
        v
    }
}

/// 读的时候每一项最多多大（再大的不要：图片除外，图片走文件传输）
pub const MAX_TEXT: usize = 4 << 20;
pub const MAX_RICH: usize = 16 << 20;
/// 图片像素上限（8K × 8K）：再大的不读，免得一次吃掉几百 MB 内存
pub const MAX_PIXELS: u64 = 8192 * 8192;

/// 一块系统剪贴板
pub trait Board {
    /// 剪贴板的变化计数：内容变了它就变（Windows 序号、Mac changeCount）
    fn seq(&mut self) -> u64;
    fn read(&mut self) -> Result<Content, String>;
    /// 清空后一次写入所有格式
    fn write(&mut self, c: &Content) -> Result<(), String>;
    fn get_text(&mut self) -> Option<String> {
        self.read().ok().and_then(|c| c.text)
    }
    fn set_text(&mut self, t: &str) -> Result<(), String> {
        self.write(&Content { text: Some(t.to_string()), ..Default::default() })
    }
}

/// 本机的剪贴板（Windows / macOS 的完整实现；其他系统只有纯文字）
pub fn native() -> Result<Box<dyn Board>, String> {
    #[cfg(windows)]
    return Ok(Box::new(win::Win::new()?));
    #[cfg(target_os = "macos")]
    return Ok(Box::new(mac::Mac::new()));
    #[cfg(not(any(windows, target_os = "macos")))]
    return Ok(Box::new(TextOnly { cb: arboard::Clipboard::new().map_err(|e| e.to_string())?, n: 0 }));
}

#[cfg(not(any(windows, target_os = "macos")))]
struct TextOnly {
    cb: arboard::Clipboard,
    n: u64,
}

#[cfg(not(any(windows, target_os = "macos")))]
impl Board for TextOnly {
    fn seq(&mut self) -> u64 {
        // 没有变化计数：每次都当变了（只有纯文字，读一次很便宜）
        self.n += 1;
        self.n
    }
    fn read(&mut self) -> Result<Content, String> {
        Ok(Content { text: self.cb.get_text().ok(), ..Default::default() })
    }
    fn write(&mut self, c: &Content) -> Result<(), String> {
        self.cb.set_text(c.text.clone().unwrap_or_default()).map_err(|e| e.to_string())
    }
}

/// 测试用：内存里的剪贴板，两个引擎各一块
#[derive(Clone, Default)]
pub struct Memory(pub std::sync::Arc<std::sync::Mutex<(u64, Content)>>);

impl Board for Memory {
    fn seq(&mut self) -> u64 {
        self.0.lock().unwrap().0
    }
    fn read(&mut self) -> Result<Content, String> {
        Ok(self.0.lock().unwrap().1.clone())
    }
    fn write(&mut self, c: &Content) -> Result<(), String> {
        let mut g = self.0.lock().unwrap();
        g.0 += 1;
        g.1 = c.clone();
        Ok(())
    }
}

impl Memory {
    /// 像用户在这台电脑上复制了一样
    pub fn copy(&self, c: Content) {
        let mut g = self.0.lock().unwrap();
        g.0 += 1;
        g.1 = c;
    }
    pub fn get(&self) -> Content {
        self.0.lock().unwrap().1.clone()
    }
}

// —— 图片：PNG 编解码 ——

/// 4 字节一像素（bgra=true 时是 BGRA）压成 PNG。剪贴板和截屏都用：压得快比压得小重要
pub fn encode_png(px: &[u8], w: u32, h: u32, bgra: bool, opaque: bool) -> Result<Vec<u8>, String> {
    if px.len() < (w as usize) * (h as usize) * 4 {
        return Err("short".into());
    }
    let mut out = Vec::with_capacity(px.len() / 3);
    {
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(if opaque { png::ColorType::Rgb } else { png::ColorType::Rgba });
        e.set_depth(png::BitDepth::Eight);
        e.set_compression(png::Compression::Fast);
        let mut wr = e.write_header().map_err(|e| e.to_string())?;
        let n = (w as usize) * (h as usize);
        let mut buf = Vec::with_capacity(n * if opaque { 3 } else { 4 });
        for p in px[..n * 4].chunks_exact(4) {
            let (r, b) = if bgra { (p[2], p[0]) } else { (p[0], p[2]) };
            buf.push(r);
            buf.push(p[1]);
            buf.push(b);
            if !opaque {
                buf.push(p[3]);
            }
        }
        wr.write_image_data(&buf).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// PNG → RGBA
pub fn decode_png(b: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut d = png::Decoder::new(std::io::Cursor::new(b));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info().map_err(|e| e.to_string())?;
    let (w, h) = (r.info().width, r.info().height);
    if w as u64 * h as u64 > MAX_PIXELS {
        return Err("tooBig".into());
    }
    let mut buf = vec![0u8; r.output_buffer_size().ok_or("tooBig")?];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let n = (w * h) as usize;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..n * 4].to_vec(),
        png::ColorType::Rgb => buf[..n * 3].chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf[..n * 2].chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Grayscale => buf[..n].iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err("indexed".into()),
    };
    Ok((w, h, rgba))
}

/// PNG 的宽高（只读文件头）
pub fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 || &b[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    Some((u32::from_be_bytes(b[16..20].try_into().ok()?), u32::from_be_bytes(b[20..24].try_into().ok()?)))
}

// —— Windows 的格式（纯字节处理，放在这里各平台都能测） ——

/// DIB（BITMAPINFOHEADER / V5 + 像素）→ RGBA。支持 24、32 位（BI_RGB / BI_BITFIELDS），上下颠倒的也认
pub fn dib_to_rgba(b: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()));
    let i32_at = |o: usize| b.get(o..o + 4).map(|s| i32::from_le_bytes(s.try_into().unwrap()));
    let u16_at = |o: usize| b.get(o..o + 2).map(|s| u16::from_le_bytes(s.try_into().unwrap()));
    let hsize = u32_at(0)? as usize;
    let w = i32_at(4)?;
    let hh = i32_at(8)?;
    let bits = u16_at(14)?;
    let comp = u32_at(16)?;
    let clr_used = u32_at(32)? as usize;
    if w <= 0 || hh == 0 || hsize < 40 {
        return None;
    }
    let (w, h) = (w as u32, hh.unsigned_abs());
    if w as u64 * h as u64 > MAX_PIXELS || !(bits == 24 || bits == 32) {
        return None;
    }
    // BI_RGB = 0，BI_BITFIELDS = 3（V3 头后面跟三个掩码）
    let mut masks = None;
    let mut off = hsize;
    if comp == 3 {
        if hsize == 40 {
            masks = Some((u32_at(40)?, u32_at(44)?, u32_at(48)?, 0));
            off += 12;
        } else {
            masks = Some((u32_at(40)?, u32_at(44)?, u32_at(48)?, u32_at(52)?));
        }
    } else if comp != 0 {
        return None;
    }
    off += clr_used * 4;
    let stride = ((w as usize * bits as usize + 31) / 32) * 4;
    if b.len() < off + stride * h as usize {
        return None;
    }
    let mut out = vec![0u8; (w * h * 4) as usize];
    let mut any_alpha = false;
    let shift = |m: u32| if m == 0 { 0 } else { m.trailing_zeros() };
    for y in 0..h as usize {
        let sy = if hh > 0 { h as usize - 1 - y } else { y };
        let row = &b[off + sy * stride..off + sy * stride + stride];
        for x in 0..w as usize {
            let o = (y * w as usize + x) * 4;
            if bits == 24 {
                let p = &row[x * 3..x * 3 + 3];
                out[o..o + 4].copy_from_slice(&[p[2], p[1], p[0], 255]);
            } else {
                let v = u32::from_le_bytes(row[x * 4..x * 4 + 4].try_into().unwrap());
                let (r, g, bl, a) = match masks {
                    Some((rm, gm, bm, am)) => (((v & rm) >> shift(rm)) as u8, ((v & gm) >> shift(gm)) as u8, ((v & bm) >> shift(bm)) as u8, if am == 0 { 0 } else { ((v & am) >> shift(am)) as u8 }),
                    None => ((v >> 16) as u8, (v >> 8) as u8, v as u8, (v >> 24) as u8),
                };
                any_alpha |= a != 0;
                out[o..o + 4].copy_from_slice(&[r, g, bl, a]);
            }
        }
    }
    // 大多数程序放 32 位 DIB 时 alpha 全是 0（不是透明）：当不透明
    if bits == 32 && !any_alpha {
        for p in out.chunks_exact_mut(4) {
            p[3] = 255;
        }
    }
    Some((w, h, out))
}

/// RGBA → 32 位 BI_RGB 自下而上的 DIB（CF_DIB）。给只认 DIB 的老程序（画图、旧版 Office）
pub fn rgba_to_dib(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(40 + (w * h * 4) as usize);
    b.extend(40u32.to_le_bytes());
    b.extend((w as i32).to_le_bytes());
    b.extend((h as i32).to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(32u16.to_le_bytes());
    b.extend(0u32.to_le_bytes()); // BI_RGB
    b.extend((w * h * 4).to_le_bytes());
    b.extend([0u8; 16]);
    for y in (0..h as usize).rev() {
        for p in rgba[y * w as usize * 4..(y + 1) * w as usize * 4].chunks_exact(4) {
            b.extend([p[2], p[1], p[0], p[3]]);
        }
    }
    b
}

/// Windows 的 "HTML Format"：带一个写着各段偏移的头。取出 StartHTML..EndHTML（整份 HTML，含片段标记）
pub fn cf_html_parse(b: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&b[..b.len().min(400)]).to_string();
    let num = |k: &str| -> Option<usize> {
        let i = head.find(k)? + k.len();
        head[i..].split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    };
    let (s, e) = match (num("StartHTML:"), num("EndHTML:")) {
        (Some(s), Some(e)) if s < e && e <= b.len() => (s, e),
        _ => match (num("StartFragment:"), num("EndFragment:")) {
            (Some(s), Some(e)) if s < e && e <= b.len() => (s, e),
            _ => return None,
        },
    };
    let s = String::from_utf8_lossy(&b[s..e]).trim_end_matches('\0').to_string();
    Some(s)
}

/// HTML → Windows 的 "HTML Format"（UTF-8，头里的偏移都是字节数）。已经是整份 HTML 的放进 body 原样用
pub fn cf_html_build(html: &str) -> Vec<u8> {
    const HEAD: &str = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n";
    let (pre, frag, post) = if let (Some(a), Some(z)) = (html.find("<!--StartFragment-->"), html.find("<!--EndFragment-->")) {
        let a2 = a + "<!--StartFragment-->".len();
        (html[..a2].to_string(), html[a2..z].to_string(), html[z..].to_string())
    } else {
        ("<html><body>\r\n<!--StartFragment-->".to_string(), html.to_string(), "<!--EndFragment-->\r\n</body></html>".to_string())
    };
    let sh = HEAD.len();
    let sf = sh + pre.len();
    let ef = sf + frag.len();
    let eh = ef + post.len();
    let head = format!("Version:0.9\r\nStartHTML:{sh:010}\r\nEndHTML:{eh:010}\r\nStartFragment:{sf:010}\r\nEndFragment:{ef:010}\r\n");
    let mut out = head.into_bytes();
    out.extend(pre.as_bytes());
    out.extend(frag.as_bytes());
    out.extend(post.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip() {
        let (w, h) = (7u32, 5u32);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| (i * 13 % 256) as u8).collect();
        let png = encode_png(&rgba, w, h, false, false).unwrap();
        assert_eq!(png_size(&png), Some((w, h)));
        let (w2, h2, back) = decode_png(&png).unwrap();
        assert_eq!((w2, h2), (w, h));
        assert_eq!(back, rgba);
        // BGRA、不透明
        let png = encode_png(&rgba, w, h, true, true).unwrap();
        let (_, _, back) = decode_png(&png).unwrap();
        assert_eq!(&back[..4], &[rgba[2], rgba[1], rgba[0], 255]);
    }

    #[test]
    fn dib_round_trip_and_zero_alpha() {
        let (w, h) = (3u32, 2u32);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [i as u8 * 10, 100, 200, 255]).collect();
        let dib = rgba_to_dib(w, h, &rgba);
        let (w2, h2, back) = dib_to_rgba(&dib).unwrap();
        assert_eq!((w2, h2), (w, h));
        assert_eq!(back, rgba);
        // 截图工具放的 32 位 DIB alpha 全 0：当不透明
        let mut z = rgba.clone();
        for p in z.chunks_exact_mut(4) {
            p[3] = 0;
        }
        let (_, _, back) = dib_to_rgba(&rgba_to_dib(w, h, &z)).unwrap();
        assert!(back.chunks_exact(4).all(|p| p[3] == 255));
    }

    #[test]
    fn dib_24_bit_top_down() {
        // 2×2，24 位，自上而下（高度为负），每行补齐到 4 字节
        let mut b = Vec::new();
        b.extend(40u32.to_le_bytes());
        b.extend(2i32.to_le_bytes());
        b.extend((-2i32).to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(24u16.to_le_bytes());
        b.extend([0u8; 24]);
        b.extend([1, 2, 3, 4, 5, 6, 0, 0]); // 第一行：BGR BGR + 2 字节补齐
        b.extend([7, 8, 9, 10, 11, 12, 0, 0]);
        let (w, h, px) = dib_to_rgba(&b).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(&px[..8], &[3, 2, 1, 255, 6, 5, 4, 255]);
        assert_eq!(&px[8..], &[9, 8, 7, 255, 12, 11, 10, 255]);
    }

    #[test]
    fn cf_html_round_trip() {
        let b = cf_html_build("<b>粗体</b> and <i>x</i>");
        let s = String::from_utf8(b.clone()).unwrap();
        assert!(s.starts_with("Version:0.9"));
        let html = cf_html_parse(&b).unwrap();
        assert!(html.contains("<!--StartFragment--><b>粗体</b> and <i>x</i><!--EndFragment-->"), "{html}");
        // 偏移指向片段
        let sf: usize = s[s.find("StartFragment:").unwrap() + 14..][..10].parse().unwrap();
        let ef: usize = s[s.find("EndFragment:").unwrap() + 12..][..10].parse().unwrap();
        assert_eq!(&b[sf..ef], "<b>粗体</b> and <i>x</i>".as_bytes());
        // 读回来的整份再写一次：片段位置不变
        let again = cf_html_build(&html);
        assert_eq!(cf_html_parse(&again).unwrap(), html);
    }

    #[test]
    fn sum_changes_with_any_part() {
        let a = Content { text: Some("x".into()), ..Default::default() };
        let mut b = a.clone();
        assert_eq!(a.sum(), b.sum());
        b.html = Some("x".into());
        assert_ne!(a.sum(), b.sum());
        let c = Content { files: vec!["/a".into()], ..Default::default() };
        assert_ne!(c.sum(), Content::default().sum());
    }
}
