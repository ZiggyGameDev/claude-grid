//! Poster frames for video files, taken from the Windows shell thumbnail cache (the same
//! frame Explorer shows), so no external decoder is needed.

use std::path::Path;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HGDIOBJ,
    ReleaseDC,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY};
use windows::core::HSTRING;

const THUMB_PX: i32 = 480;

/// PNG of the video's first frame as the shell renders it, or None if no thumbnail handler can.
pub fn video_thumbnail(path: &Path) -> Option<Vec<u8>> {
    let (w, h, mut bgra) = unsafe { shell_bitmap(path)? };
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    encode(image::RgbaImage::from_raw(w, h, bgra)?)
}

/// A plain dark 16:9 frame for videos the shell can't thumbnail; the play badge is drawn on top.
pub fn placeholder() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(320, 180, image::Rgba([0x22, 0x22, 0x26, 0xff]));
    encode(img).unwrap_or_default()
}

fn encode(img: image::RgbaImage) -> Option<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

unsafe fn shell_bitmap(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        // Already-initialised (or a different apartment) is fine: the factory works either way.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // The shell parser rejects forward slashes, which Claude's paths often use.
        let native = path.to_string_lossy().replace('/', "\\");
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(native), None).ok()?;
        let hbmp = factory
            .GetImage(SIZE { cx: THUMB_PX, cy: THUMB_PX }, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)
            .ok()?;
        let obj = HGDIOBJ(hbmp.0);
        let mut bm = BITMAP::default();
        let got = GetObjectW(obj, std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        let result = (|| {
            if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
                return None;
            }
            let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down rows
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let hdc = GetDC(None);
            let rows = GetDIBits(hdc, hbmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
            ReleaseDC(None, hdc);
            (rows == h).then_some((w as u32, h as u32, buf))
        })();
        let _ = DeleteObject(obj);
        result
    }
}

