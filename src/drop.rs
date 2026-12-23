//! Files dragged in from Explorer, and the bits of Win32 needed to know where they landed.
//!
//! winit's own drop support uses OLE, which Windows silently blocks when this process is elevated
//! and Explorer isn't. The older WM_DROPFILES message can be let through that barrier, so an
//! elevated instance turns winit's support off and listens for that instead (without any "hovering"
//! notice, which that message doesn't have).

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT, VK_V};
use windows::Win32::UI::Shell::{DefSubclassProc, DragAcceptFiles, DragFinish, DragQueryFileW, DragQueryPoint, HDROP, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{ChangeWindowMessageFilterEx, GetCursorPos, MSGFLT_ALLOW, WM_DROPFILES};

/// Undocumented, but what carries a WM_DROPFILES file list from one process to another.
const WM_COPYGLOBALDATA: u32 = 0x0049;

pub struct Dropped {
    pub paths: Vec<PathBuf>,
    /// Where they were let go, in egui points.
    pub pos: Option<egui::Pos2>,
}

struct Raw {
    paths: Vec<PathBuf>,
    client: POINT,
}

static QUEUE: Mutex<Vec<Raw>> = Mutex::new(Vec::new());
static CTX: OnceLock<egui::Context> = OnceLock::new();

/// Makes the window take WM_DROPFILES, also from less privileged processes. Call on its own thread.
pub fn accept_from_unelevated(cc: &eframe::CreationContext) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = cc.window_handle() else { return };
    let RawWindowHandle::Win32(h) = handle.as_raw() else { return };
    let hwnd = HWND(h.hwnd.get() as *mut _);
    let _ = CTX.set(cc.egui_ctx.clone());
    unsafe {
        for msg in [WM_DROPFILES, WM_COPYGLOBALDATA] {
            if let Err(e) = ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None) {
                log!("drop: can't let message {msg:#x} through: {e}");
            }
        }
        if !SetWindowSubclass(hwnd, Some(on_message), 1, 0).as_bool() {
            log!("drop: can't listen for dropped files");
            return;
        }
        DragAcceptFiles(hwnd, true);
    }
}

unsafe extern "system" fn on_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    if msg != WM_DROPFILES {
        return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    }
    let drop = HDROP(wparam.0 as *mut _);
    let mut client = POINT::default();
    let mut paths = Vec::new();
    unsafe {
        let _ = DragQueryPoint(drop, &mut client);
        for i in 0..DragQueryFileW(drop, u32::MAX, None) {
            let mut buf = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
            let len = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
            paths.push(PathBuf::from(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&buf[..len])));
        }
        DragFinish(drop);
    }
    if let Ok(mut q) = QUEUE.lock() {
        q.push(Raw { paths, client });
    }
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
    LRESULT(0)
}

/// Everything dropped since the last call, by either route.
pub fn take(ctx: &egui::Context) -> Option<Dropped> {
    let ppp = ctx.pixels_per_point();
    let raw = QUEUE.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
    let mut pos = raw.last().map(|r| egui::pos2(r.client.x as f32 / ppp, r.client.y as f32 / ppp));
    let mut paths: Vec<PathBuf> = raw.into_iter().flat_map(|r| r.paths).collect();
    paths.extend(ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>()));
    if paths.is_empty() {
        return None;
    }
    pos = pos.or_else(|| cursor_pos(ctx));
    Some(Dropped { paths, pos })
}

/// The mouse position from the OS: the window gets no mouse events while something is dragged over it.
pub fn cursor_pos(ctx: &egui::Context) -> Option<egui::Pos2> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok()?;
    let ppp = ctx.pixels_per_point();
    let origin = ctx.input(|i| i.viewport().inner_rect)?.min;
    Some(egui::pos2(p.x as f32 / ppp, p.y as f32 / ppp) - origin.to_vec2())
}

/// Shift, asked of the OS because the window that is being dragged from has the keyboard.
pub fn shift_down() -> bool {
    unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) < 0 }
}

/// Whether Ctrl+V is held, as of the last keyboard message handled. egui reports nothing at all
/// for a paste when the clipboard holds files.
pub fn ctrl_v_down() -> bool {
    let down = |k: u16| unsafe { GetKeyState(k as i32) < 0 };
    down(VK_V.0) && down(VK_CONTROL.0) && !down(VK_MENU.0)
}
