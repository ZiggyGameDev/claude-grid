//! Multi-format clipboard writes arboard can't do, such as an animated GIF that keeps its
//! animation when pasted.

use std::path::Path;
use windows::Win32::Foundation::{GlobalFree, HANDLE};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP};
use windows::core::w;

pub fn is_gif(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")
}

/// Files and folders copied in Explorer.
pub fn copied_files() -> Vec<std::path::PathBuf> {
    arboard::Clipboard::new().and_then(|mut c| c.get().file_list()).unwrap_or_default()
}

/// Puts a GIF on the clipboard as the file itself (chat apps, browsers' upload boxes and Explorer
/// paste that with its animation), as raw "GIF" data (apps that read the format directly), and as
/// a first-frame bitmap for apps that only take still images.
pub fn copy_gif(file: &Path, bytes: &[u8]) {
    let gif_format = unsafe { RegisterClipboardFormatW(w!("GIF")) };
    let drop_effect = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
    let mut formats: Vec<(u32, Vec<u8>)> = vec![
        (CF_HDROP.0 as u32, drop_files(file)),
        (drop_effect, 1u32.to_le_bytes().to_vec()), // DROPEFFECT_COPY
        (gif_format, bytes.to_vec()),
    ];
    if let Some(dib) = first_frame_dib(bytes) {
        formats.push((CF_DIB.0 as u32, dib));
    }
    set(&formats);
}

/// A DROPFILES block listing one file, for CF_HDROP.
fn drop_files(path: &Path) -> Vec<u8> {
    let native = path.to_string_lossy().replace('/', "\\");
    let mut out = Vec::new();
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles: list starts right after this header
    out.extend_from_slice(&[0; 8]); // pt
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for u in native.encode_utf16().chain([0, 0]) {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// The first frame as a 32-bit bottom-up DIB (BITMAPINFOHEADER + pixels).
fn first_frame_dib(bytes: &[u8]) -> Option<Vec<u8>> {
    let rgba = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (w, h) = rgba.dimensions();
    let mut out = Vec::with_capacity(40 + (w * h * 4) as usize);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bit count
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(w * h * 4).to_le_bytes());
    out.extend_from_slice(&[0; 16]); // resolution, palette counts
    for row in rgba.rows().rev() {
        for p in row {
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    Some(out)
}

/// Replaces the clipboard with all `formats` at once. Retries briefly when another app has it open.
fn set(formats: &[(u32, Vec<u8>)]) {
    unsafe {
        let mut opened = false;
        for _ in 0..20 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return;
        }
        if EmptyClipboard().is_ok() {
            for (format, data) in formats {
                let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)) else { continue };
                let p = GlobalLock(h) as *mut u8;
                if p.is_null() {
                    let _ = GlobalFree(Some(h));
                    continue;
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                let _ = GlobalUnlock(h);
                // On success the clipboard owns the memory; only free it if the hand-off failed.
                if SetClipboardData(*format, Some(HANDLE(h.0))).is_err() {
                    let _ = GlobalFree(Some(h));
                }
            }
        }
        let _ = CloseClipboard();
    }
}
