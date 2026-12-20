//! Self-update: notice when the exe this process was launched from is replaced by a new build, and
//! hand the window over to the new build once nothing is in flight.
//!
//! The handoff runs in four steps, coordinated through a small JSON file next to `state.json`:
//!
//! 1. The old instance waits until every session is idle (see `App::update_blockers`), writes
//!    `handoff.json` (window placement, which panes were live, drafts, unseen flags, ...), stops its
//!    `claude` processes and launches the new exe with `--handoff <path>`.
//! 2. The new instance claims the file by renaming it to `handoff.<pid>.json` before opening its
//!    window, then resumes each live pane's conversation.
//! 3. Once the new window has drawn a couple of frames it deletes the claimed file.
//! 4. The old instance, still showing its window underneath, sees both files gone and closes. If
//!    the new instance never claims the file or dies before it is ready, the old instance takes the
//!    handoff back and resumes its own sessions, so a broken build costs nothing.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Handoff {
    pub window: Option<WindowState>,
    pub active: usize,
    pub tabs: Vec<TabHandoff>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct WindowState {
    pub pos: [f32; 2],
    pub size: [f32; 2],
    pub maximized: bool,
    pub minimized: bool,
    pub focused: bool,
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct TabHandoff {
    pub id: u64,
    pub focused: usize,
    pub zoomed: Option<usize>,
    pub panes: Vec<PaneHandoff>,
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct PaneHandoff {
    /// Whether the pane had a running session; only those are restarted.
    pub live: bool,
    pub session_id: Option<String>,
    pub unseen: bool,
    pub draft: String,
    pub color: Option<[u8; 4]>,
    pub model_choice: Option<String>,
    pub permission_mode: Option<String>,
    pub bash_context: Vec<String>,
    /// The last "Done in ..." line: duration ms, turns, finished-at unix ms.
    pub done: Option<(u64, u64, u64)>,
}

pub fn handoff_path() -> PathBuf {
    crate::app::config_dir().join("handoff.json")
}

fn claimed_path(pid: u32) -> PathBuf {
    crate::app::config_dir().join(format!("handoff.{pid}.json"))
}

/// Called by a freshly launched instance: claim the handoff named by `--handoff`, if any.
pub fn claim_from_args() -> Option<(Handoff, PathBuf)> {
    let path = std::env::args().skip_while(|a| a != "--handoff").nth(1).map(PathBuf::from)?;
    let claimed = claimed_path(std::process::id());
    if let Err(e) = std::fs::rename(&path, &claimed) {
        log!("update: could not claim handoff {path:?}: {e}");
        return None;
    }
    let parsed = std::fs::read_to_string(&claimed).ok().and_then(|s| serde_json::from_str(&s).ok());
    match parsed {
        Some(h) => {
            log!("update: claimed handoff from previous instance");
            Some((h, claimed))
        }
        None => {
            log!("update: handoff file unreadable, starting fresh");
            let _ = std::fs::remove_file(&claimed);
            None
        }
    }
}

/// Watches the launch exe for a replacement build.
pub struct Watcher {
    pub exe: PathBuf,
    ready: Arc<AtomicBool>,
}

impl Watcher {
    pub fn start(ctx: &egui::Context) -> Option<Self> {
        if std::env::var_os("CLAUDE_GRID_NO_UPDATE").is_some() {
            return None;
        }
        let exe = launch_exe()?;
        let launched = stamp(&exe);
        log!("update: watching {exe:?} for new builds");
        let ready = Arc::new(AtomicBool::new(false));
        let (flag, path, ctx) = (ready.clone(), exe.clone(), ctx.clone());
        std::thread::spawn(move || {
            let mut last = launched;
            loop {
                std::thread::sleep(Duration::from_secs(2));
                let now = stamp(&path);
                // A new build counts once it differs from what we launched, has stopped changing
                // since the previous poll (the linker is done writing), and looks like an exe.
                let ok = now.is_some() && now != launched && now == last && looks_like_exe(&path);
                if ok != flag.load(Ordering::Relaxed) {
                    log!("update: new build {}", if ok { "ready" } else { "no longer ready" });
                    flag.store(ok, Ordering::Relaxed);
                    ctx.request_repaint();
                }
                last = now;
            }
        });
        Some(Self { exe, ready })
    }

    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }
}

/// The exe path this process was started from. Read once at startup, because the build renames
/// the running exe aside (Windows allows renaming a running exe, not overwriting it).
fn launch_exe() -> Option<PathBuf> {
    static EXE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    EXE.get_or_init(|| std::env::current_exe().ok()).clone()
}

/// Call at the very start of `main`, before anything can rename the exe.
pub fn remember_launch_exe() {
    let _ = launch_exe();
}

fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

fn looks_like_exe(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 2];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head == b"MZ"
}

/// Start the new build with the handoff file. Returns the child so its exit can be noticed.
pub fn launch(exe: &Path, handoff: &Path) -> std::io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let dir = exe.parent().unwrap_or(Path::new("."));
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--handoff").arg(handoff).current_dir(dir);
    // If this instance runs inside a job (e.g. launched from a terminal that kills its children),
    // break the new one out so it survives this one exiting. Not every job allows that.
    cmd.creation_flags(CREATE_BREAKAWAY_FROM_JOB);
    cmd.spawn().or_else(|e| {
        log!("update: breakaway launch failed ({e}), retrying without");
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--handoff").arg(handoff).current_dir(dir);
        cmd.spawn()
    })
}

/// Where a running handoff stands, as seen from the old instance.
pub enum Progress {
    /// The new instance hasn't claimed the file yet.
    Unclaimed,
    /// Claimed; the new window isn't up yet.
    Starting,
    /// The new window is up: close this one.
    Done,
}

pub fn progress(child_pid: u32) -> Progress {
    if handoff_path().exists() {
        Progress::Unclaimed
    } else if claimed_path(child_pid).exists() {
        Progress::Starting
    } else {
        Progress::Done
    }
}

/// Take the handoff back after the new instance failed. `None` if it was claimed after all.
pub fn reclaim(child_pid: u32) -> Option<Handoff> {
    let ours = crate::app::config_dir().join("handoff.reclaimed.json");
    let from = [handoff_path(), claimed_path(child_pid)];
    let taken = from.iter().any(|p| std::fs::rename(p, &ours).is_ok());
    if !taken {
        return None;
    }
    let h = std::fs::read_to_string(&ours).ok().and_then(|s| serde_json::from_str(&s).ok());
    let _ = std::fs::remove_file(&ours);
    h
}

/// The new instance is on screen: release the old one.
pub fn finish(claimed: &Path) {
    let _ = std::fs::remove_file(claimed);
    log!("update: handoff complete");
}

/// Delete the exe the build renamed aside, once the process holding it has exited.
pub fn clean_old_exe() {
    let Some(exe) = launch_exe() else { return };
    let Some(stem) = exe.file_stem().map(|s| s.to_string_lossy().to_string()) else { return };
    let old = exe.with_file_name(format!("{stem}.old.exe"));
    std::thread::spawn(move || {
        for _ in 0..60 {
            if !old.exists() || std::fs::remove_file(&old).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

pub fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub fn from_unix_ms(ms: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(ms)
}
