//! 클립보드 (NSPasteboard). changeCount 를 500ms 마다 확인해서 바뀌면 Clipboard 이벤트.
//! 텍스트가 없고 이미지(PNG·TIFF)가 있으면 PNG 로 바꿔 ClipboardImage 이벤트.
//! 우리가 넣은 내용(SetClipboard·SetClipboardImage)은 되돌려 보내지 않는다. 비밀번호 관리자가 표시한 내용(Concealed/Transient)도 안 보낸다.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString};
use taildesk_proto::DesktopEvent;

use crate::shared::Shared;

/// 원격으로 보내는 클립보드 텍스트 최대 크기
const MAX_TEXT: usize = 4 * 1024 * 1024;
/// 원격으로 보내는 클립보드 이미지(PNG) 최대 크기
pub const MAX_IMAGE: usize = 20 * 1024 * 1024;
/// PNG 로 바꿀 TIFF 최대 크기 (아주 큰 그림은 변환하지 않음)
const MAX_TIFF: usize = 256 * 1024 * 1024;

pub enum ClipMsg {
    Set(String),
    Get(u64),
    SetImage(Vec<u8>),
}

pub fn spawn(shared: Arc<Shared>) -> Sender<ClipMsg> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new().name("td-clip".into()).spawn(move || run(shared, rx)).expect("클립보드 스레드");
    tx
}

pub fn read_text() -> Option<String> {
    autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        pb.stringForType(unsafe { NSPasteboardTypeString }).map(|s| s.to_string())
    })
}

pub fn write_text(text: &str) -> isize {
    autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        pb.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
        pb.changeCount()
    })
}

/// 클립보드 이미지 (PNG)
#[derive(Debug, Clone, PartialEq)]
pub struct ClipImage {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// PNG 머리(IHDR)에서 크기
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() >= 24 && png.starts_with(b"\x89PNG\r\n\x1a\n") && &png[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
        let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
        (w > 0 && h > 0).then_some((w, h))
    } else {
        None
    }
}

/// 대지의 이미지 → PNG. PNG 가 있으면 그대로, TIFF 만 있으면 NSBitmapImageRep 로 변환.
pub fn read_image(pb: &NSPasteboard) -> Option<ClipImage> {
    autoreleasepool(|_| {
        let (png_t, tiff_t) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
        let avail = pb.availableTypeFromArray(&NSArray::from_slice(&[png_t, tiff_t]))?;
        if avail.isEqualToString(png_t) {
            let d = pb.dataForType(png_t)?;
            if d.len() > MAX_IMAGE {
                tracing::info!("클립보드 이미지가 너무 커서 보내지 않음 ({} 바이트)", d.len());
                return None;
            }
            let png = d.to_vec();
            let (width, height) = png_size(&png)?;
            return Some(ClipImage { png, width, height });
        }
        let d = pb.dataForType(tiff_t)?;
        if d.len() > MAX_TIFF {
            tracing::info!("클립보드 TIFF 가 너무 커서 변환하지 않음 ({} 바이트)", d.len());
            return None;
        }
        let rep = NSBitmapImageRep::imageRepWithData(&d)?;
        let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }?.to_vec();
        if png.len() > MAX_IMAGE {
            tracing::info!("클립보드 이미지가 너무 커서 보내지 않음 (PNG {} 바이트)", png.len());
            return None;
        }
        let (width, height) = png_size(&png).unwrap_or((rep.pixelsWide().max(0) as u32, rep.pixelsHigh().max(0) as u32));
        Some(ClipImage { png, width, height })
    })
}

/// PNG 를 대지에 (PNG + TIFF — TIFF 만 읽는 앱도 있음). 돌려주는 값: 새 changeCount
pub fn write_image(pb: &NSPasteboard, png: &[u8]) -> Result<isize, String> {
    if png_size(png).is_none() {
        return Err("PNG 이미지가 아닙니다".into());
    }
    autoreleasepool(|_| {
        let (png_t, tiff_t) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
        let data = NSData::with_bytes(png);
        let tiff = NSBitmapImageRep::imageRepWithData(&data).and_then(|r| r.TIFFRepresentation());
        let types = if tiff.is_some() { NSArray::from_slice(&[png_t, tiff_t]) } else { NSArray::from_slice(&[png_t]) };
        unsafe { pb.declareTypes_owner(&types, None) };
        if !pb.setData_forType(Some(&data), png_t) {
            return Err("클립보드에 이미지를 넣지 못했습니다".into());
        }
        if let Some(t) = tiff {
            pb.setData_forType(Some(&t), tiff_t);
        }
        Ok(pb.changeCount())
    })
}

fn change_count() -> isize {
    autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount())
}

/// 비밀번호 관리자 등이 '공유하지 말 것'으로 표시한 내용인가 (nspasteboard.org 규약)
fn is_concealed() -> bool {
    autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        let Some(types) = pb.types() else { return false };
        types.iter().any(|t| {
            let s = t.to_string();
            s == "org.nspasteboard.ConcealedType" || s == "org.nspasteboard.TransientType" || s == "org.nspasteboard.AutoGeneratedType"
        })
    })
}

fn run(shared: Arc<Shared>, rx: Receiver<ClipMsg>) {
    let mut last = change_count();
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(ClipMsg::Set(text)) => {
                last = write_text(&text);
            }
            Ok(ClipMsg::Get(req)) => {
                shared.send(DesktopEvent::ClipboardReply { req, text: read_text() });
            }
            Ok(ClipMsg::SetImage(png)) => match autoreleasepool(|_| write_image(&NSPasteboard::generalPasteboard(), &png)) {
                Ok(c) => {
                    tracing::info!("클립보드 ← 이미지 ({} 바이트)", png.len());
                    last = c;
                }
                Err(e) => shared.log("warn", format!("클립보드 이미지 쓰기 실패: {e}")),
            },
            Err(RecvTimeoutError::Timeout) => {
                let c = change_count();
                if c != last {
                    last = c;
                    if is_concealed() {
                        continue;
                    }
                    match read_text() {
                        Some(text) if !text.is_empty() => {
                            if text.len() <= MAX_TEXT {
                                shared.send(DesktopEvent::Clipboard { text });
                            }
                        }
                        _ => {
                            let img = autoreleasepool(|_| read_image(&NSPasteboard::generalPasteboard()));
                            if let Some(ClipImage { png, width, height }) = img {
                                tracing::info!("클립보드 이미지 {width}x{height} ({} 바이트)", png.len());
                                shared.send(DesktopEvent::ClipboardImage { png, width, height });
                            }
                        }
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::msg_send;

    /// 사용자 클립보드는 건드리지 않도록 이름 붙은 별도 대지에서 시험
    struct TestBoard(objc2::rc::Retained<NSPasteboard>);
    impl TestBoard {
        fn new(tag: &str) -> Self {
            let name = NSString::from_str(&format!("com.taildesk.test.{tag}.{}", std::process::id()));
            TestBoard(NSPasteboard::pasteboardWithName(&name))
        }
    }
    impl Drop for TestBoard {
        fn drop(&mut self) {
            let _: () = unsafe { msg_send![&*self.0, releaseGlobally] };
        }
    }

    fn sample_png(w: usize, h: usize) -> Vec<u8> {
        let bgra: Vec<u8> = (0..w * h).flat_map(|i| [(i * 40) as u8, 128, 255 - (i * 30) as u8, 255]).collect();
        taildesk_media::encode_image(&bgra, w, h, w * 4, w, h, taildesk_media::ImageKind::Png).unwrap().0
    }

    #[test]
    fn png_header() {
        let png = sample_png(3, 2);
        assert_eq!(png_size(&png), Some((3, 2)));
        assert_eq!(png_size(b"GIF89a................."), None);
    }

    #[test]
    fn png_roundtrip_on_private_board() {
        let b = TestBoard::new("png");
        let png = sample_png(5, 4);
        let c0 = b.0.changeCount();
        let c = write_image(&b.0, &png).unwrap();
        assert!(c > c0);
        let types: Vec<String> = b.0.types().unwrap().iter().map(|t| t.to_string()).collect();
        assert!(types.iter().any(|t| t == "public.png"), "{types:?}");
        assert!(types.iter().any(|t| t == "public.tiff"), "{types:?}");
        let img = read_image(&b.0).expect("이미지");
        assert_eq!((img.width, img.height), (5, 4));
        assert_eq!(img.png, png, "PNG 는 그대로 돌아와야 함");
        assert!(write_image(&b.0, b"not png").is_err());
    }

    #[test]
    fn tiff_only_converted_to_png() {
        let b = TestBoard::new("tiff");
        let png = sample_png(7, 3);
        let tiff = autoreleasepool(|_| NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&png)).unwrap().TIFFRepresentation().unwrap().to_vec());
        autoreleasepool(|_| {
            let t = unsafe { NSPasteboardTypeTIFF };
            unsafe { b.0.declareTypes_owner(&NSArray::from_slice(&[t]), None) };
            assert!(b.0.setData_forType(Some(&NSData::with_bytes(&tiff)), t));
        });
        let img = read_image(&b.0).expect("TIFF → PNG");
        assert_eq!((img.width, img.height), (7, 3));
        assert_eq!(png_size(&img.png), Some((7, 3)));
    }

    #[test]
    fn text_only_board_has_no_image() {
        let b = TestBoard::new("text");
        autoreleasepool(|_| {
            b.0.clearContents();
            b.0.setString_forType(&NSString::from_str("글자만"), unsafe { NSPasteboardTypeString });
        });
        assert!(read_image(&b.0).is_none());
    }
}
