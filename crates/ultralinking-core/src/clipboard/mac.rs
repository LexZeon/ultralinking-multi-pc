//! macOS 剪贴板（NSPasteboard）：public.utf8-plain-text、public.html、public.rtf、public.png（TIFF 转 PNG）、public.file-url

use super::{Board, Content, MAX_RICH, MAX_TEXT};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardItem, NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardTypeHTML, NSPasteboardTypePNG, NSPasteboardTypeRTF, NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString, NSURL};
use std::path::PathBuf;

pub struct Mac;

impl Mac {
    pub fn new() -> Mac {
        Mac
    }
}

fn pb() -> Retained<NSPasteboard> {
    NSPasteboard::generalPasteboard()
}

fn data(item: &NSPasteboardItem, t: &NSPasteboardType, max: usize) -> Option<Vec<u8>> {
    let d = item.dataForType(t)?;
    if d.len() > max {
        return None;
    }
    Some(d.to_vec())
}

fn tiff_to_png(tiff: &[u8]) -> Option<Vec<u8>> {
    let d = NSData::with_bytes(tiff);
    let rep = NSBitmapImageRep::imageRepWithData(&d)?;
    let props = NSDictionary::new();
    let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }?;
    Some(png.to_vec())
}

impl Board for Mac {
    fn seq(&mut self) -> u64 {
        pb().changeCount() as u64
    }

    fn read(&mut self) -> Result<Content, String> {
        autoreleasepool(|_| {
            let pb = pb();
            let mut c = Content::default();
            let Some(items) = pb.pasteboardItems() else { return Ok(c) };
            // 复制的文件：每个文件一项，各有一个 public.file-url
            for it in items.iter() {
                if let Some(s) = it.stringForType(unsafe { NSPasteboardTypeFileURL }) {
                    let url = NSURL::URLWithString(&s);
                    if let Some(p) = url.and_then(|u| u.path()) {
                        c.files.push(PathBuf::from(p.to_string()));
                    }
                }
            }
            let Some(first) = items.firstObject() else { return Ok(c) };
            if let Some(b) = data(&first, unsafe { NSPasteboardTypeString }, MAX_TEXT) {
                c.text = Some(String::from_utf8_lossy(&b).to_string());
            }
            if !c.files.is_empty() {
                // Finder 复制文件时还会放图标（TIFF）和文件名：只要文件
                return Ok(c);
            }
            if let Some(b) = data(&first, unsafe { NSPasteboardTypeHTML }, MAX_RICH) {
                c.html = Some(String::from_utf8_lossy(&b).to_string());
            }
            if let Some(b) = data(&first, unsafe { NSPasteboardTypeRTF }, MAX_RICH) {
                c.rtf = Some(String::from_utf8_lossy(&b).to_string());
            }
            if let Some(b) = data(&first, unsafe { NSPasteboardTypePNG }, 256 << 20) {
                c.png = Some(b);
            } else if let Some(b) = data(&first, unsafe { NSPasteboardTypeTIFF }, 512 << 20) {
                c.png = tiff_to_png(&b);
            }
            Ok(c)
        })
    }

    fn write(&mut self, c: &Content) -> Result<(), String> {
        autoreleasepool(|_| {
            let pb = pb();
            let mut objs: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = Vec::new();
            if !c.files.is_empty() {
                // 每个文件一项（Finder 粘贴时一项一个文件）
                for (i, f) in c.files.iter().enumerate() {
                    let it = NSPasteboardItem::new();
                    let url = NSURL::fileURLWithPath(&NSString::from_str(&f.to_string_lossy()));
                    if let Some(s) = url.absoluteString() {
                        it.setString_forType(&s, unsafe { NSPasteboardTypeFileURL });
                    }
                    if i == 0 {
                        if let Some(t) = &c.text {
                            it.setString_forType(&NSString::from_str(t), unsafe { NSPasteboardTypeString });
                        }
                    }
                    objs.push(ProtocolObject::from_retained(it));
                }
            } else {
                let it = NSPasteboardItem::new();
                if let Some(t) = &c.text {
                    it.setString_forType(&NSString::from_str(t), unsafe { NSPasteboardTypeString });
                }
                if let Some(h) = &c.html {
                    it.setData_forType(&NSData::with_bytes(h.as_bytes()), unsafe { NSPasteboardTypeHTML });
                }
                if let Some(r) = &c.rtf {
                    it.setData_forType(&NSData::with_bytes(r.as_bytes()), unsafe { NSPasteboardTypeRTF });
                }
                if let Some(p) = &c.png {
                    it.setData_forType(&NSData::with_bytes(p), unsafe { NSPasteboardTypePNG });
                    // 有的老程序只认 TIFF
                    if let Some(rep) = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(p)) {
                        if let Some(t) = rep.TIFFRepresentation() {
                            it.setData_forType(&t, unsafe { NSPasteboardTypeTIFF });
                        }
                    }
                }
                objs.push(ProtocolObject::from_retained(it));
            }
            pb.clearContents();
            let arr = NSArray::from_retained_slice(&objs);
            if pb.writeObjects(&arr) {
                Ok(())
            } else {
                Err("writeObjects".into())
            }
        })
    }
}
