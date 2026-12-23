//! In-app video playback on the Windows Media Foundation media engine: it decodes (with
//! hardware help where available) and plays the audio itself; we pull each new video frame
//! into a WIC bitmap and upload it as an egui texture.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmap, IWICImagingFactory, WICBitmapCacheOnLoad,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFMediaEngine, IMFMediaEngineClassFactory, IMFMediaEngineNotify,
    IMFMediaEngineNotify_Impl, MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
    MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_VERSION, MFCreateAttributes, MFStartup,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{BSTR, implement};

#[derive(Default)]
struct Flags {
    loaded: AtomicBool,
    error: AtomicBool,
}

#[implement(IMFMediaEngineNotify)]
struct Notify {
    ctx: egui::Context,
    flags: Arc<Flags>,
}

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, _param1: usize, _param2: u32) -> windows::core::Result<()> {
        match event as i32 {
            e if e == MF_MEDIA_ENGINE_EVENT_ERROR.0 => self.flags.error.store(true, Ordering::Relaxed),
            e if e == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 => self.flags.loaded.store(true, Ordering::Relaxed),
            _ => {}
        }
        self.ctx.request_repaint();
        Ok(())
    }
}

pub struct VideoPlayer {
    pub path: PathBuf,
    engine: IMFMediaEngine,
    wic: IWICImagingFactory,
    bitmap: Option<(IWICBitmap, u32, u32)>,
    flags: Arc<Flags>,
    texture: Option<egui::TextureHandle>,
    last_pts: Option<i64>,
    pixels: Vec<u8>,
}

impl VideoPlayer {
    /// Starts playing `path` (looping); None if Media Foundation isn't available at all.
    pub fn open(ctx: &egui::Context, path: &Path) -> Option<Self> {
        static STARTUP: std::sync::Once = std::sync::Once::new();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            STARTUP.call_once(|| {
                let _ = MFStartup(MF_VERSION, 0);
            });
            let flags = Arc::new(Flags::default());
            let notify: IMFMediaEngineNotify = Notify { ctx: ctx.clone(), flags: flags.clone() }.into();
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2).ok()?;
            let attrs = attrs?;
            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify).ok()?;
            attrs.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32).ok()?;
            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let engine = factory.CreateInstance(0, &attrs).ok()?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let native = path.to_string_lossy().replace('/', "\\");
            let _ = engine.SetLoop(true);
            let _ = engine.SetAutoPlay(true);
            if engine.SetSource(&BSTR::from(native)).is_err() {
                flags.error.store(true, Ordering::Relaxed);
            }
            Some(Self { path: path.to_path_buf(), engine, wic, bitmap: None, flags, texture: None, last_pts: None, pixels: Vec::new() })
        }
    }

    pub fn failed(&self) -> bool {
        self.flags.error.load(Ordering::Relaxed)
    }

    /// Native frame size once the file's metadata has loaded.
    pub fn size(&self) -> Option<egui::Vec2> {
        if !self.flags.loaded.load(Ordering::Relaxed) {
            return None;
        }
        let (mut w, mut h) = (0u32, 0u32);
        unsafe { self.engine.GetNativeVideoSize(Some(&mut w), Some(&mut h)).ok()? };
        (w > 0 && h > 0).then(|| egui::vec2(w as f32, h as f32))
    }

    pub fn paused(&self) -> bool {
        unsafe { self.engine.IsPaused().as_bool() }
    }

    pub fn toggle(&self) {
        unsafe {
            let _ = if self.paused() { self.engine.Play() } else { self.engine.Pause() };
        }
    }

    pub fn set_playing(&self, playing: bool) {
        if playing == self.paused() {
            unsafe {
                let _ = if playing { self.engine.Play() } else { self.engine.Pause() };
            }
        }
    }

    pub fn time(&self) -> f64 {
        unsafe { self.engine.GetCurrentTime() }
    }

    /// Length in seconds; NaN until known, infinite for live streams.
    pub fn duration(&self) -> f64 {
        unsafe { self.engine.GetDuration() }
    }

    pub fn seek(&self, secs: f64) {
        unsafe {
            let _ = self.engine.SetCurrentTime(secs);
        }
    }

    pub fn muted(&self) -> bool {
        unsafe { self.engine.GetMuted().as_bool() }
    }

    pub fn set_muted(&self, muted: bool) {
        unsafe {
            let _ = self.engine.SetMuted(muted);
        }
    }

    /// Pulls the newest decoded frame into the texture if there is one, and returns the texture.
    pub fn frame(&mut self, ctx: &egui::Context) -> Option<&egui::TextureHandle> {
        if let Some(size) = self.size() {
            let pts = unsafe { self.engine.OnVideoStreamTick() }.ok();
            if pts.is_some() && pts != self.last_pts {
                if self.transfer(ctx, size.x as u32, size.y as u32).is_some() {
                    self.last_pts = pts;
                }
            }
        }
        if !self.paused() {
            ctx.request_repaint();
        }
        self.texture.as_ref()
    }

    fn transfer(&mut self, ctx: &egui::Context, w: u32, h: u32) -> Option<()> {
        unsafe {
            if !matches!(&self.bitmap, Some((_, bw, bh)) if *bw == w && *bh == h) {
                let bmp = self.wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppBGRA, WICBitmapCacheOnLoad).ok()?;
                self.bitmap = Some((bmp, w, h));
            }
            let (bmp, _, _) = self.bitmap.as_ref()?;
            let dst = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
            self.engine.TransferVideoFrame(bmp, None, &dst, None).ok()?;
            self.pixels.resize((w * h * 4) as usize, 0);
            bmp.CopyPixels(std::ptr::null(), w * 4, &mut self.pixels).ok()?;
        }
        for px in self.pixels.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &self.pixels);
        match &mut self.texture {
            Some(t) => t.set(image, egui::TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture(format!("video:{}", self.path.display()), image, egui::TextureOptions::LINEAR)),
        }
        Some(())
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

/// "1:05" / "1:02:03".
pub fn clock(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "--:--".into();
    }
    let s = secs as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}
