use crate::feed;
use crate::footer::{self, FooterAction, FooterCtx, InputState};
use crate::update::{self, Handoff, PaneHandoff, Progress, TabHandoff, WindowState};
use crate::session::{Entry, Img, Session, Status, media_for_path, transcript_exists};
use crate::view::{self, ACCENT, DIM, Lightbox, plural};
use egui::{Align2, Color32, CornerRadius, FontId, Frame, Key, Margin, Modifiers, Rect, RichText, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use egui_commonmark::CommonMarkCache;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const BG: Color32 = Color32::from_gray(0x0c);
const PANE_BG: Color32 = Color32::from_gray(0x0c);
const BORDER: Color32 = Color32::from_gray(0x2a);
const FOCUS: Color32 = Color32::from_rgb(0x3b, 0x78, 0xff);
/// Dot on a tab or pane that finished its work but hasn't been clicked since.
const DONE: Color32 = Color32::from_rgb(0xe5, 0xc0, 0x7b);
const GAP: f32 = 4.0;
/// Width of each of the minimise / maximise / close buttons in the tab bar.
const CHROME_BTN_W: f32 = 46.0;
/// Empty tab-bar space always kept free (about a centimetre) to grab and move the window by.
const DRAG_MIN_W: f32 = 40.0;
/// Space taken by the "+" new-tab button, including its item spacing.
const PLUS_W: f32 = 28.0;
/// Narrowest a tab gets when there are too many to fit.
const MIN_TAB_W: f32 = 44.0;
const PALETTE: [[u8; 3]; 7] = [
    [0x2e, 0x7d, 0x32],
    [0x15, 0x65, 0xc0],
    [0x6a, 0x1b, 0x9a],
    [0x00, 0x83, 0x8f],
    [0xc6, 0x28, 0x28],
    [0xef, 0x6c, 0x00],
    [0xad, 0x14, 0x57],
];
const PANE_LABELS: [&str; 4] = ["p1", "p2", "p4", "p3"];
/// Panes shown at once; a tab holds one or more pages of this many.
const PAGE: usize = 4;
/// Width of each page number on a tab with more than one page.
const PAGE_CHIP_W: f32 = 20.0;

/// Where a pane sits: "p1" on the first page, "page 2 p1" on later ones.
fn place(i: usize) -> String {
    match i / PAGE {
        0 => PANE_LABELS[i].to_string(),
        page => format!("page {} {}", page + 1, PANE_LABELS[i % PAGE]),
    }
}

/// The pane order after some started or stopped working: starters go to the very front, and ones
/// that just finished go right behind everything still working, ahead of the longer-idle panes.
fn queue_order(was: &[bool], now: &[bool]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..now.len()).collect();
    for i in (0..now.len()).rev().filter(|&i| now[i] && !was[i]) {
        order.retain(|&j| j != i);
        order.insert(0, i);
    }
    for i in (0..now.len()).rev().filter(|&i| was[i] && !now[i]) {
        order.retain(|&j| j != i);
        let at = order.iter().rposition(|&j| now[j]).map_or(0, |p| p + 1);
        order.insert(at, i);
    }
    order
}

#[derive(Serialize, Deserialize, Clone)]
struct TabConfig {
    id: u64,
    name: String,
    color: [u8; 3],
    cwd: PathBuf,
    sessions: Vec<Option<String>>,
    #[serde(default)]
    history: Vec<String>,
    #[serde(default)]
    args: String,
    /// Per pane: whether it was mid-turn when last saved, so the next launch continues it.
    #[serde(default)]
    running: Vec<bool>,
    /// Per pane: whether it had a session open, so "resume last setup" reopens exactly those.
    #[serde(default)]
    live: Vec<bool>,
    #[serde(default)]
    focused: usize,
}

#[derive(Serialize, Deserialize)]
struct Config {
    tabs: Vec<TabConfig>,
    active: usize,
    claude_args: Vec<String>,
    /// When this was written (unix ms), shown in the "resume last setup?" prompt.
    #[serde(default)]
    saved_at: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self { tabs: Vec::new(), active: 0, claude_args: vec!["--dangerously-skip-permissions".into()], saved_at: 0 }
    }
}

fn new_tab_config(cwd: &std::path::Path, index: usize) -> TabConfig {
    TabConfig {
        id: rand_id(),
        name: cwd.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Claude".into()),
        color: PALETTE[index % PALETTE.len()],
        cwd: cwd.to_path_buf(),
        sessions: vec![None; 4],
        history: Vec::new(),
        args: String::new(),
        running: Vec::new(),
        live: Vec::new(),
        focused: 0,
    }
}

/// "14:32 today (25m ago)", "09:10 yesterday (1d ago)" or "2026-12-14 09:10 (6d ago)".
fn when(t: std::time::SystemTime) -> String {
    let secs = t.elapsed().unwrap_or_default().as_secs();
    let ago = match secs / 60 {
        0 => "just now".to_string(),
        m @ 1..=59 => format!("{m}m ago"),
        m @ 60..=1439 => format!("{}h {}m ago", m / 60, m % 60),
        m => format!("{}d ago", m / 1440),
    };
    let day = |t: std::time::SystemTime| (update::unix_ms(t) as i64 / 1000 + crate::log::local_offset_secs()).div_euclid(86_400);
    let days_back = day(std::time::SystemTime::now()) - day(t);
    let date = match days_back {
        0 => "today".to_string(),
        1 => "yesterday".to_string(),
        _ => crate::log::date(t),
    };
    format!("{} {date} ({ago})", crate::log::clock(t))
}

/// Whether a pane had a session open when the app last saved. Older state files lack the flag,
/// so fall back to whether it has a conversation to resume.
fn pane_was_live(tab: &Tab, i: usize) -> bool {
    match tab.cfg.live.get(i) {
        Some(live) => *live,
        None => tab.panes[i].saved_id.is_some(),
    }
}

fn rand_id() -> u64 {
    uuid::Uuid::new_v4().as_u64_pair().0
}

fn config_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CLAUDE_GRID_CONFIG") {
        return PathBuf::from(p);
    }
    dirs::config_dir().unwrap_or_default().join("claude-grid").join("state.json")
}

/// Tabs from `restore.json` beside the state file are put in front of the current ones (skipping
/// any already open), then the file is renamed so it applies once. Panes come back empty, each
/// remembering its last conversation.
fn merge_restore_file(cfg: &mut Config) -> bool {
    let path = config_path().with_file_name("restore.json");
    let Ok(text) = std::fs::read_to_string(&path) else { return false };
    let _ = std::fs::rename(&path, path.with_file_name("restore.done.json"));
    let restored: Config = match serde_json::from_str(&text) {
        Ok(c) => c,
        Err(e) => {
            log!("restore: could not read restore.json: {e}");
            return false;
        }
    };
    let mut add: Vec<TabConfig> = restored
        .tabs
        .into_iter()
        .filter(|t| !cfg.tabs.iter().any(|c| c.id == t.id))
        .map(|t| TabConfig { live: Vec::new(), running: Vec::new(), ..t })
        .collect();
    log!("restore: adding {} tabs from restore.json", add.len());
    cfg.active += add.len();
    add.append(&mut cfg.tabs);
    cfg.tabs = add;
    true
}

pub fn config_dir() -> PathBuf {
    config_path().parent().map(PathBuf::from).unwrap_or_default()
}

#[derive(Default)]
struct Pane {
    session: Option<Session>,
    inp: InputState,
    popup: Option<Badge>,
    attachments: Vec<(Img, &'static str)>,
    md: CommonMarkCache,
    saved_id: Option<String>,
    jump: Option<view::Jump>,
    heights: view::HeightCache,
    derived: Option<Derived>,
    seen_sends: u64,
    /// The message box's widget id, once it has been drawn.
    input_id: Option<egui::Id>,
    /// Identifies the pane within its tab wherever sorting moves it, so its widgets keep their
    /// focus, cursor and scroll position.
    slot: usize,
    /// Whether it was working when the panes were last sorted.
    was_working: bool,
}

impl Pane {
    /// Mid-turn, or about to start on a queued prompt.
    fn working(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.status == Status::Busy || (s.status == Status::Idle && s.queued_count() > 0))
    }

    /// Nothing here that removing the pane would lose.
    fn vacant(&self) -> bool {
        self.session.is_none() && self.attachments.is_empty() && self.inp.text.trim().is_empty()
    }
}

struct Derived {
    key: (u64, usize, Status),
    agents: Vec<AgentInfo>,
    artifacts: Vec<(String, String)>,
    feed: Vec<feed::FeedItem>,
}

struct Tab {
    cfg: TabConfig,
    /// Every page's panes in queue order, `PAGE` to a page.
    panes: Vec<Pane>,
    /// Index into `panes`; the page shown is always the one holding it.
    focused: usize,
    zoomed: Option<usize>,
    recent: Option<std::sync::Arc<std::sync::Mutex<Option<Vec<crate::session::PastSession>>>>>,
    recent_at: Option<std::time::Instant>,
}

impl Tab {
    fn new(cfg: TabConfig) -> Self {
        let panes: Vec<Pane> = (0..cfg.sessions.len().max(1).next_multiple_of(PAGE))
            .map(|i| Pane {
                slot: i,
                saved_id: cfg.sessions.get(i).cloned().flatten().filter(|id| transcript_exists(id)),
                ..Default::default()
            })
            .collect();
        let focused = cfg.focused.min(panes.len() - 1);
        Self { cfg, panes, focused, zoomed: None, recent: None, recent_at: None }
    }

    fn page(&self) -> usize {
        self.focused / PAGE
    }

    fn pages(&self) -> usize {
        self.panes.len() / PAGE
    }

    fn set_page(&mut self, page: usize) {
        self.focused = page.min(self.pages() - 1) * PAGE + self.focused % PAGE;
        if self.zoomed.is_some() {
            self.zoomed = Some(self.focused);
        }
    }

    fn grow(&mut self) {
        for _ in 0..PAGE {
            let slot = (0..).find(|n| self.panes.iter().all(|p| p.slot != *n)).expect("a free slot number");
            self.panes.push(Pane { slot, ..Default::default() });
        }
    }

    fn add_page(&mut self) {
        self.grow();
        self.zoomed = None;
        self.focused = self.panes.len() - PAGE;
    }

    /// Whether the open panes would fit on one page fewer.
    fn can_remove_page(&self) -> bool {
        self.pages() > 1 && self.panes.iter().filter(|p| p.vacant()).count() >= PAGE
    }

    /// Drop a page's worth of empty panes, the last ones first; the rest close up.
    fn remove_page(&mut self) {
        if !self.can_remove_page() {
            return;
        }
        let (focused, zoomed) = self.held_slots();
        for _ in 0..PAGE {
            if let Some(i) = self.panes.iter().rposition(Pane::vacant) {
                self.panes.remove(i);
            }
        }
        self.hold_slots(focused, zoomed);
    }

    fn held_slots(&self) -> (usize, Option<usize>) {
        (self.panes[self.focused].slot, self.zoomed.map(|z| self.panes[z].slot))
    }

    /// Point focus and zoom back at the same panes after they moved.
    fn hold_slots(&mut self, focused: usize, zoomed: Option<usize>) {
        let find = |slot: usize| self.panes.iter().position(|p| p.slot == slot);
        let (f, z) = (find(focused), zoomed.and_then(find));
        self.focused = f.unwrap_or(self.focused.min(self.panes.len() - 1));
        self.zoomed = z;
    }

    /// Reorder panes that started or finished working (see `queue_order`). Focus stays on the same
    /// pane, so the page shown follows it. Returns whether anything changed.
    fn sort_panes(&mut self) -> bool {
        let now: Vec<bool> = self.panes.iter().map(Pane::working).collect();
        // A pane closed mid-turn didn't finish; it just stays where it is, empty.
        let was: Vec<bool> = self.panes.iter().map(|p| p.was_working && p.session.is_some()).collect();
        for (p, now) in self.panes.iter_mut().zip(&now) {
            p.was_working = *now;
        }
        if was == now {
            return false;
        }
        let (focused, zoomed) = self.held_slots();
        let mut old: Vec<Option<Pane>> = std::mem::take(&mut self.panes).into_iter().map(Some).collect();
        self.panes = queue_order(&was, &now).into_iter().filter_map(|i| old[i].take()).collect();
        self.hold_slots(focused, zoomed);
        true
    }

    fn recent_sessions(&mut self, ctx: &egui::Context) -> Option<Vec<crate::session::PastSession>> {
        let stale = self.recent_at.is_none_or(|t| t.elapsed().as_secs() > 20);
        if stale {
            let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
            let keep = self.recent.as_ref().and_then(|r| r.lock().unwrap().clone());
            *slot.lock().unwrap() = keep;
            let (cwd, ctx, s2) = (self.cfg.cwd.clone(), ctx.clone(), slot.clone());
            std::thread::spawn(move || {
                let list = crate::session::list_sessions(&cwd, 30);
                *s2.lock().unwrap() = Some(list);
                ctx.request_repaint();
            });
            self.recent = Some(slot);
            self.recent_at = Some(std::time::Instant::now());
        }
        self.recent.as_ref()?.lock().unwrap().clone()
    }

    fn busy(&self) -> bool {
        self.panes.iter().any(|p| p.session.as_ref().is_some_and(|s| s.status == Status::Busy))
    }

    fn unseen(&self) -> bool {
        self.panes.iter().any(|p| p.session.as_ref().is_some_and(|s| s.unseen))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Badge {
    Agents,
    Artifacts,
    Feed,
}

enum PaneAction {
    Focus,
    ResumeId(String),
    Start { resume: bool },
    ToggleZoom,
    Stop,
    Jump(usize),
}

pub struct App {
    tabs: Vec<Tab>,
    active: usize,
    claude_args: Vec<String>,
    lightbox: Option<Lightbox>,
    file_view: Option<view::FileView>,
    focus_input: bool,
    settings: Option<(usize, TabConfig)>,
    dirty: bool,
    click_refocus: bool,
    autostart: Option<String>,
    transcript_rects: Vec<Rect>,
    /// Where the tabs and the whole tab bar were drawn, for dropping files on them.
    tab_rects: Vec<Rect>,
    tab_bar_rect: Rect,
    /// Ctrl+V was already down last frame.
    paste_held: bool,
    /// Watches for a new build of the exe; see `update.rs`.
    updater: Option<update::Watcher>,
    last_input: std::time::Instant,
    /// Since when nothing has stood in the way of installing a ready update.
    update_clear_since: Option<std::time::Instant>,
    /// The user clicked the update badge: skip the wait for them to pause.
    update_now: bool,
    handing_off: Option<HandingOff>,
    /// Set once the new instance has taken over; this one only waits to close.
    handed_off: bool,
    /// A handoff from the previous instance, applied on the first frame.
    restore: Option<Handoff>,
    /// The claimed handoff file and frames drawn since; deleting it releases the old instance.
    claimed: Option<(PathBuf, u32)>,
    start_minimized: bool,
    /// The "resume last setup?" prompt on a fresh launch, with the highlighted option.
    startup_choice: Option<usize>,
    /// When the state file was last written by the previous run.
    last_saved: Option<std::time::SystemTime>,
}

struct HandingOff {
    child: std::process::Child,
    started: std::time::Instant,
}

impl App {
    pub fn new(ctx: &egui::Context, handoff: Option<(Handoff, PathBuf)>) -> Self {
        let mut cfg: Config = std::fs::read_to_string(config_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let merged = merge_restore_file(&mut cfg);
        let tabs: Vec<Tab> = cfg.tabs.into_iter().map(Tab::new).collect();
        let active = cfg.active.min(tabs.len().saturating_sub(1));
        // Older state files lack the stamp; the file's own modified time is close enough.
        let last_saved = (cfg.saved_at > 0)
            .then(|| update::from_unix_ms(cfg.saved_at))
            .or_else(|| std::fs::metadata(config_path()).and_then(|m| m.modified()).ok());
        let fresh_launch = handoff.is_none() && !tabs.is_empty() && !std::env::args().any(|a| a == "--prompt");
        let start_minimized = handoff.as_ref().and_then(|(h, _)| h.window.as_ref()).is_some_and(|w| w.minimized);
        let (restore, claimed) = match handoff {
            Some((h, path)) => (Some(h), Some((path, 0))),
            None => (None, None),
        };
        Self {
            tabs,
            active,
            claude_args: cfg.claude_args,
            lightbox: None,
            file_view: None,
            focus_input: true,
            settings: None,
            dirty: merged,
            click_refocus: false,
            autostart: if restore.is_some() { None } else { std::env::args().skip_while(|a| a != "--prompt").nth(1) },
            transcript_rects: Vec::new(),
            tab_rects: Vec::new(),
            tab_bar_rect: Rect::NOTHING,
            paste_held: false,
            updater: update::Watcher::start(ctx),
            last_input: std::time::Instant::now(),
            update_clear_since: None,
            update_now: false,
            handing_off: None,
            handed_off: false,
            restore,
            claimed,
            start_minimized,
            startup_choice: fresh_launch.then_some(0),
            last_saved,
        }
    }

    /// Draw the launch prompt while it is open; returns whether it is (and so owns the keys).
    fn startup_ui(&mut self, ctx: &egui::Context) -> bool {
        let Some(mut sel) = self.startup_choice else { return false };
        let (up, down, enter, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        if up || down {
            sel = 1 - sel;
        }
        let sessions: usize = self
            .tabs
            .iter()
            .map(|t| (0..t.panes.len()).filter(|&i| pane_was_live(t, i)).count())
            .sum();
        let running: Vec<String> = self
            .tabs
            .iter()
            .flat_map(|t| {
                (0..t.panes.len())
                    .filter(|&i| t.cfg.running.get(i).copied().unwrap_or(false) && t.panes[i].saved_id.is_some())
                    .map(move |i| format!("{} · {}", t.cfg.name, place(i)))
            })
            .collect();
        let mut clicked = None;
        egui::Modal::new(egui::Id::unique("startup-choice")).show(ctx, |ui| {
            ui.set_min_width(480.0);
            ui.set_max_width(480.0);
            ui.label(RichText::new("Welcome back").heading().color(Color32::WHITE));
            ui.add_space(4.0);
            if let Some(t) = self.last_saved {
                ui.label(RichText::new(format!("Last setup from {}", when(t))).color(Color32::from_gray(0xcc)));
            }
            ui.label(RichText::new(format!(
                "{} · {}",
                plural(self.tabs.len(), "tab", "tabs"),
                plural(sessions, "session", "sessions")
            )).color(DIM));
            if !running.is_empty() {
                ui.add_space(6.0);
                let head = "Mid-task when closed (resuming continues the work):";
                ui.label(RichText::new(head).color(DONE));
                for r in &running {
                    ui.label(RichText::new(format!("  • {r}")).color(DONE));
                }
            }
            ui.add_space(12.0);
            let options = [
                ("Resume last setup", "Reopen every tab and continue each conversation.", "Enter"),
                ("Start fresh", "Keep every tab, but open their grids empty.", "Esc"),
            ];
            for (i, (title, detail, key)) in options.into_iter().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(vec2(480.0, 52.0), Sense::click());
                if resp.hovered() {
                    sel = i;
                }
                let active = sel == i;
                let fill = if active { Color32::from_gray(0x26) } else { Color32::from_gray(0x18) };
                let stroke = if active { Stroke::new(1.5, ACCENT) } else { Stroke::new(1.0, BORDER) };
                ui.painter().rect(rect, 6, fill, stroke, egui::StrokeKind::Inside);
                let p = ui.painter();
                p.text(rect.left_top() + vec2(14.0, 9.0), Align2::LEFT_TOP, title, FontId::proportional(15.0), Color32::WHITE);
                p.text(rect.left_top() + vec2(14.0, 30.0), Align2::LEFT_TOP, detail, FontId::proportional(12.0), DIM);
                p.text(rect.right_center() - vec2(14.0, 0.0), Align2::RIGHT_CENTER, key, FontId::monospace(12.0), DIM);
                if resp.clicked() {
                    clicked = Some(i);
                }
                ui.add_space(6.0);
            }
        });
        let choice = clicked.or(if esc { Some(1) } else if enter { Some(sel) } else { None });
        self.startup_choice = Some(sel);
        match choice {
            Some(0) => {
                self.startup_choice = None;
                self.resume_last_setup(ctx);
            }
            Some(_) => {
                self.startup_choice = None;
                log!("startup: starting fresh; tabs kept, no sessions reopened");
                let path = config_path();
                let _ = std::fs::copy(&path, path.with_file_name("state.prev.json"));
                self.focus_input = true;
                self.dirty = true;
            }
            None => {}
        }
        true
    }

    /// Reopen every pane that had a session at last close; ones that were mid-turn carry on.
    fn resume_last_setup(&mut self, ctx: &egui::Context) {
        let active = self.active;
        let focused: Vec<usize> = self.tabs.iter().map(|t| t.focused).collect();
        for ti in 0..self.tabs.len() {
            for pi in 0..self.tabs[ti].panes.len() {
                let tab = &self.tabs[ti];
                if !pane_was_live(tab, pi) {
                    continue;
                }
                let resume = tab.panes[pi].saved_id.is_some();
                let running = resume && tab.cfg.running.get(pi).copied().unwrap_or(false);
                log!("startup: reopening {} {} (resume {resume}, running {running})", tab.cfg.name, place(pi));
                self.active = ti;
                self.apply(pi, PaneAction::Start { resume }, ctx);
                if running && let Some(s) = self.tabs[ti].panes[pi].session.as_mut() {
                    s.send("Claude Grid was closed while you were working. Continue where you left off.".into(), Vec::new());
                }
            }
        }
        for (tab, f) in self.tabs.iter_mut().zip(focused) {
            tab.focused = f;
        }
        self.active = active;
        self.focus_input = true;
    }

    /// What would be interrupted if the app restarted into a new build right now.
    fn update_blockers(&self) -> Vec<String> {
        let mut out = Vec::new();
        for tab in &self.tabs {
            for (pi, p) in tab.panes.iter().enumerate() {
                let who = format!("{} · {}", tab.cfg.name, place(pi));
                if let Some(why) = p.session.as_ref().and_then(|s| s.busy_reason()) {
                    out.push(format!("{who} is {why}"));
                }
                if !p.attachments.is_empty() {
                    out.push(format!("{who} has an unsent attachment"));
                }
                if p.inp.pending_send.is_some() {
                    out.push(format!("{who} is starting"));
                }
            }
        }
        if self.settings.is_some() {
            out.push("Tab settings are open".into());
        }
        out
    }

    /// Install a ready update once nothing is in flight and the user has paused, or follow a
    /// handoff that is already under way.
    fn drive_update(&mut self, ctx: &egui::Context) {
        use std::time::{Duration, Instant};
        if self.handed_off {
            return;
        }
        if let Some(h) = self.handing_off.as_mut() {
            let pid = h.child.id();
            let exited = matches!(h.child.try_wait(), Ok(Some(_)));
            let waited = h.started.elapsed();
            match update::progress(pid) {
                Progress::Done => {
                    log!("update: new instance (pid {pid}) is up, closing");
                    self.handed_off = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
                Progress::Unclaimed if exited || waited > Duration::from_secs(30) => self.take_back(ctx, "never started"),
                Progress::Starting if exited => self.take_back(ctx, "exited while starting"),
                Progress::Starting if waited > Duration::from_secs(90) => self.take_back(ctx, "hung while starting"),
                _ => {}
            }
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        if !self.updater.as_ref().is_some_and(|w| w.ready()) {
            self.update_clear_since = None;
            return;
        }
        if !self.update_blockers().is_empty() {
            self.update_clear_since = None;
            ctx.request_repaint_after(Duration::from_secs(2));
            return;
        }
        let clear_for = self.update_clear_since.get_or_insert_with(Instant::now).elapsed();
        let (minimized, focused) = ctx.input(|i| (i.viewport().minimized == Some(true), i.viewport().focused != Some(false)));
        // Never restart under someone actively using the window: in the foreground wait for a
        // longer pause, since a restart resets scroll positions and open popups.
        let (quiet, settle) = match () {
            _ if self.update_now => (Duration::ZERO, Duration::ZERO),
            _ if minimized || !focused => (Duration::from_secs(3), Duration::from_secs(3)),
            _ => (Duration::from_secs(20), Duration::from_secs(3)),
        };
        let idle = self.last_input.elapsed();
        if idle >= quiet && clear_for >= settle {
            self.start_handoff(ctx);
        } else {
            ctx.request_repaint_after(quiet.saturating_sub(idle).max(settle.saturating_sub(clear_for)).max(Duration::from_millis(250)));
        }
    }

    fn snapshot(&self, ctx: &egui::Context) -> Handoff {
        let window = ctx.input(|i| {
            let v = i.viewport();
            Some(WindowState {
                pos: v.outer_rect?.min.into(),
                size: v.inner_rect?.size().into(),
                maximized: v.maximized.unwrap_or(false),
                minimized: v.minimized.unwrap_or(false),
                focused: v.focused.unwrap_or(true),
            })
        });
        let tabs = self
            .tabs
            .iter()
            .map(|tab| TabHandoff {
                id: tab.cfg.id,
                focused: tab.focused,
                zoomed: tab.zoomed,
                panes: tab
                    .panes
                    .iter()
                    .map(|p| {
                        let s = p.session.as_ref().filter(|s| s.status != Status::Exited);
                        let done = s.and_then(|s| {
                            s.entries.iter().rev().find_map(|e| match e {
                                Entry::Done { duration_ms, turns, at } => Some(Some((*duration_ms, *turns, update::unix_ms(*at)))),
                                Entry::User { .. } => Some(None),
                                _ => None,
                            })?
                        });
                        PaneHandoff {
                            live: s.is_some(),
                            session_id: s
                                .filter(|s| s.entries.iter().any(|e| matches!(e, Entry::User { .. })))
                                .and_then(|s| s.session_id.clone()),
                            unseen: s.is_some_and(|s| s.unseen),
                            draft: p.inp.text.clone(),
                            color: p.inp.color.map(|c| c.to_array()),
                            model_choice: s.and_then(|s| s.model_choice.clone()),
                            permission_mode: s.map(|s| s.permission_mode.clone()),
                            bash_context: s.map(|s| s.bash_context.clone()).unwrap_or_default(),
                            done,
                        }
                    })
                    .collect(),
            })
            .collect();
        Handoff { window, active: self.active, tabs }
    }

    fn start_handoff(&mut self, ctx: &egui::Context) {
        let Some(exe) = self.updater.as_ref().map(|w| w.exe.clone()) else { return };
        let handoff = self.snapshot(ctx);
        let path = update::handoff_path();
        let written = serde_json::to_string(&handoff).map_err(std::io::Error::other).and_then(|json| std::fs::write(&path, json));
        if let Err(e) = written {
            log!("update: could not write handoff: {e}; giving up on this build");
            self.updater = None;
            return;
        }
        self.save_state(true);
        // Stop the CLI processes so the new instance can resume the same conversations. The
        // sessions stay in place (transcripts still drawn) until this window closes.
        for tab in &mut self.tabs {
            for p in &mut tab.panes {
                if let Some(s) = p.session.as_mut() {
                    s.kill();
                }
            }
        }
        match update::launch(&exe, &path) {
            Ok(child) => {
                log!("update: launched new build (pid {}), handing over", child.id());
                self.handing_off = Some(HandingOff { child, started: std::time::Instant::now() });
            }
            Err(e) => {
                log!("update: could not launch new build: {e}");
                let _ = std::fs::remove_file(&path);
                self.recover(handoff, ctx);
            }
        }
        self.update_now = false;
        self.update_clear_since = None;
    }

    /// The new instance failed: take the handoff back and carry on in this one.
    fn take_back(&mut self, ctx: &egui::Context, why: &str) {
        let Some(mut h) = self.handing_off.take() else { return };
        let pid = h.child.id();
        let Some(handoff) = update::reclaim(pid) else {
            // Claimed after all; keep waiting for it.
            self.handing_off = Some(h);
            return;
        };
        log!("update: new build {why}; resuming here");
        let _ = h.child.kill();
        self.recover(handoff, ctx);
    }

    fn recover(&mut self, handoff: Handoff, ctx: &egui::Context) {
        self.restore_handoff(handoff, ctx);
        // Only a newer build than the one that just failed should trigger another attempt.
        self.updater = update::Watcher::start(ctx);
    }

    /// Resume the panes that were live in the previous instance, as they were.
    fn restore_handoff(&mut self, h: Handoff, ctx: &egui::Context) {
        for th in &h.tabs {
            let Some(ti) = self.tabs.iter().position(|t| t.cfg.id == th.id) else { continue };
            self.active = ti;
            while self.tabs[ti].panes.len() < th.panes.len() {
                self.tabs[ti].grow();
            }
            for (pi, ph) in th.panes.iter().enumerate().take(self.tabs[ti].panes.len()) {
                let pane = &mut self.tabs[ti].panes[pi];
                pane.inp.text = ph.draft.clone();
                pane.inp.color = ph.color.map(|[r, g, b, a]| Color32::from_rgba_premultiplied(r, g, b, a));
                if ph.session_id.is_some() {
                    pane.saved_id = ph.session_id.clone();
                }
                if !ph.live {
                    continue;
                }
                self.apply(pi, PaneAction::Start { resume: ph.session_id.is_some() }, ctx);
                let Some(s) = self.tabs[ti].panes[pi].session.as_mut() else { continue };
                s.unseen = ph.unseen;
                s.resume_marker = false;
                s.bash_context = ph.bash_context.clone();
                s.restore_settings(ph.model_choice.as_deref(), ph.permission_mode.as_deref());
                if let Some((duration_ms, turns, at)) = ph.done {
                    s.restore_tail.push(Entry::Done { duration_ms, turns, at: update::from_unix_ms(at) });
                }
            }
            let tab = &mut self.tabs[ti];
            tab.focused = th.focused.min(tab.panes.len() - 1);
            tab.zoomed = th.zoomed.filter(|&z| z < tab.panes.len());
        }
        self.active = h
            .tabs
            .get(h.active)
            .and_then(|th| self.tabs.iter().position(|t| t.cfg.id == th.id))
            .unwrap_or_else(|| h.active.min(self.tabs.len().saturating_sub(1)));
        self.focus_input = true;
    }

    fn save(&mut self) {
        self.save_state(false);
    }

    fn save_state(&mut self, wait: bool) {
        // Mid-handoff the sessions are stopped; the new instance owns the state file now.
        if self.handed_off || self.handing_off.is_some() {
            return;
        }
        let tabs = self
            .tabs
            .iter()
            .map(|t| TabConfig {
                live: t.panes.iter().map(|p| p.session.as_ref().is_some_and(|s| s.status != Status::Exited)).collect(),
                focused: t.focused,
                running: t.panes.iter().map(|p| p.session.as_ref().is_some_and(|s| s.status == Status::Busy)).collect(),
                sessions: t
                    .panes
                    .iter()
                    .map(|p| {
                        p.session
                            .as_ref()
                            .filter(|s| s.entries.iter().any(|e| matches!(e, Entry::User { .. })))
                            .and_then(|s| s.session_id.clone())
                            .or_else(|| p.saved_id.clone())
                    })
                    .collect(),
                ..t.cfg.clone()
            })
            .collect();
        let cfg = Config {
            tabs,
            active: self.active,
            claude_args: self.claude_args.clone(),
            saved_at: update::unix_ms(std::time::SystemTime::now()),
        };
        self.dirty = false;
        let Ok(json) = serde_json::to_string_pretty(&cfg) else { return };
        write_state(json, wait);
    }

    fn poll_sessions(&mut self, ctx: &egui::Context, minimized: bool, window_focused: bool) {
        let mut needs_attention = false;
        // Hold panes still while a mouse button is down, so none moves mid-click or mid-selection.
        let pointer_down = ctx.input(|i| i.pointer.any_down());
        for (ti, tab) in self.tabs.iter_mut().enumerate() {
            let page = tab.page();
            for (pi, pane) in tab.panes.iter_mut().enumerate() {
                let Some(s) = pane.session.as_mut() else { continue };
                s.set_visible(!minimized && ti == self.active && tab.zoomed.map_or(pi / PAGE == page, |z| z == pi));
                let before = s.session_id.clone();
                let was_unseen = s.unseen;
                let was_busy = s.status == Status::Busy;
                s.poll();
                // Keep the saved "running" flags current, so a crash or close mid-turn is resumed.
                if (s.status == Status::Busy) != was_busy {
                    self.dirty = true;
                }
                needs_attention |= s.unseen && !was_unseen;
                if s.session_id != before && s.entries.iter().any(|e| matches!(e, Entry::User { .. })) {
                    pane.saved_id = s.session_id.clone();
                    self.dirty = true;
                }
                // "Done" stays yellow until the pane is clicked or starts working again.
                if s.status == Status::Busy {
                    s.unseen = false;
                }
            }
            if !pointer_down && tab.sort_panes() {
                self.dirty = true;
            }
        }
        if needs_attention && (minimized || !window_focused) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }
    }

    fn handle_hotkeys(&mut self, ctx: &egui::Context) {
        let zoom = take_key(ctx, Key::Z, |m| m.shift && m.alt && !m.ctrl);
        let prev = take_key(ctx, Key::Tab, |m| m.ctrl && m.shift);
        let next = take_key(ctx, Key::Tab, |m| m.ctrl && !m.shift);
        let mode = take_key(ctx, Key::Tab, |m| m.shift && !m.ctrl && !m.alt);
        let verbose = take_key(ctx, Key::O, |m| m.ctrl && !m.shift && !m.alt);
        let model = take_key(ctx, Key::P, |m| m.alt && !m.ctrl);
        let page_next = take_key(ctx, Key::PageDown, |m| m.ctrl);
        let page_prev = take_key(ctx, Key::PageUp, |m| m.ctrl);
        let new_tab = take_key(ctx, Key::T, |m| m.ctrl && !m.shift && !m.alt);
        let digits = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        let jump = digits.iter().position(|k| take_key(ctx, *k, |m| m.ctrl && !m.alt && !m.shift));
        let pane_next = take_key(ctx, Key::ArrowRight, |m| m.alt && !m.ctrl);
        let pane_prev = take_key(ctx, Key::ArrowLeft, |m| m.alt && !m.ctrl);
        let pane_down = take_key(ctx, Key::ArrowDown, |m| m.alt && !m.ctrl);
        let pane_up = take_key(ctx, Key::ArrowUp, |m| m.alt && !m.ctrl);
        if self.click_refocus {
            self.click_refocus = false;
            if ctx.memory(|m| m.focused().is_none()) {
                self.focus_input = true;
            }
        }
        if new_tab {
            self.add_tab();
        }
        if self.tabs.is_empty() {
            return;
        }
        if let Some(d) = jump {
            self.active = if d == 8 { self.tabs.len() - 1 } else { d.min(self.tabs.len() - 1) };
            self.focus_input = true;
            self.dirty = true;
        }
        let tab = &mut self.tabs[self.active];
        if pane_next || pane_prev || pane_down || pane_up {
            let f = tab.focused;
            // Left and right run on through every page; up and down stay on this one.
            let n = tab.panes.len();
            tab.focused = if pane_next {
                (f + 1) % n
            } else if pane_prev {
                (f + n - 1) % n
            } else {
                f / PAGE * PAGE + (f + 2) % PAGE
            };
            if tab.zoomed.is_some() {
                tab.zoomed = Some(tab.focused);
            }
            self.focus_input = true;
        }
        if zoom {
            tab.zoomed = if tab.zoomed.is_some() { None } else { Some(tab.focused) };
            self.focus_input = true;
        }
        let pane = &mut tab.panes[tab.focused];
        if verbose {
            pane.inp.verbose = !pane.inp.verbose;
        }
        if model {
            pane.inp.model_picker = !pane.inp.model_picker;
        }
        if let Some(s) = pane.session.as_mut() {
            if mode {
                footer::cycle_mode(s);
            }
        }
        let next = next || page_next;
        let prev = prev || page_prev;
        if next || prev {
            // Step through the tab's pages before moving on to the next tab.
            let n = self.tabs.len();
            let (page, pages) = (self.tabs[self.active].page(), self.tabs[self.active].pages());
            if next && page + 1 < pages {
                self.tabs[self.active].set_page(page + 1);
            } else if prev && page > 0 {
                self.tabs[self.active].set_page(page - 1);
            } else if next {
                self.active = (self.active + 1) % n;
                self.tabs[self.active].set_page(0);
            } else {
                self.active = (self.active + n - 1) % n;
                self.tabs[self.active].set_page(usize::MAX);
            }
            self.focus_input = true;
            self.dirty = true;
        }

        self.handle_paste(ctx);
    }

    /// Ctrl+V of a picture, or of files and folders copied in Explorer.
    fn handle_paste(&mut self, ctx: &egui::Context) {
        let (images, text, released, focused) = ctx.input(|i| {
            let images: Vec<_> = i
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::PasteImage(img) => Some(img.clone()),
                    _ => None,
                })
                .collect();
            let text = i.events.iter().any(|e| matches!(e, egui::Event::Paste(_)));
            let released = i.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::V, pressed: false, modifiers, .. } if modifiers.ctrl && !modifiers.alt));
            (images, text, released, i.viewport().focused != Some(false))
        });
        // A quick tap can be over before this frame, leaving only the key's release to go by.
        let down = crate::drop::ctrl_v_down();
        let pressed = (down || released) && !self.paste_held;
        self.paste_held = down;
        if self.settings.is_some() || self.startup_choice.is_some() {
            return;
        }
        if !images.is_empty() || (pressed && focused && !text) {
            let files = crate::clipboard::copied_files();
            if !files.is_empty() {
                let target = self.tabs[self.active].focused;
                self.add_paths(ctx, target, files, false);
                return;
            }
        }
        let tab = &mut self.tabs[self.active];
        for img in images {
            if let Some(png) = encode_png(&img) {
                tab.panes[tab.focused].attachments.push((Img::from_bytes(png, "png"), "image/png"));
            }
        }
    }

    /// Files and folders dropped from Explorer: into the pane under the mouse, onto a tab for its
    /// focused pane, or (folders) onto the rest of the tab bar to open them as tabs.
    fn handle_drops(&mut self, ctx: &egui::Context, pane_rects: &[(usize, Rect)]) {
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            self.drop_hint(ctx, pane_rects);
        }
        let Some(dropped) = crate::drop::take(ctx) else { return };
        if self.startup_choice.is_some() {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        if let Some((_, edit)) = self.settings.as_mut() {
            if let Some(dir) = dropped.paths.iter().find(|p| p.is_dir()) {
                edit.cwd = dir.clone();
            }
            return;
        }
        let on_bar = dropped.pos.is_some_and(|p| self.tab_bar_rect.contains(p));
        let on_tab = dropped.pos.and_then(|p| self.tab_rects.iter().position(|r| r.contains(p)));
        if self.tabs.is_empty() || (on_bar && on_tab.is_none()) {
            for dir in dropped.paths.iter().filter(|p| p.is_dir()) {
                self.open_tab(dir);
            }
            return;
        }
        if let Some(i) = on_tab {
            self.active = i;
            self.dirty = true;
        }
        let target = dropped
            .pos
            .filter(|_| on_tab.is_none())
            .and_then(|p| pane_rects.iter().find(|(_, r)| r.contains(p)).map(|(i, _)| *i))
            .unwrap_or(self.tabs[self.active].focused);
        self.add_paths(ctx, target, dropped.paths, crate::drop::shift_down());
    }

    /// Outlines where files being dragged over the window would land.
    fn drop_hint(&self, ctx: &egui::Context, pane_rects: &[(usize, Rect)]) {
        if self.startup_choice.is_some() || self.settings.is_some() {
            return;
        }
        let Some(p) = crate::drop::cursor_pos(ctx) else { return };
        let tab = self.tab_rects.iter().find(|r| r.contains(p));
        let pane = pane_rects.iter().map(|(_, r)| r).find(|r| r.contains(p));
        let (rect, text) = match (tab.or(pane), self.tab_bar_rect.contains(p) || self.tabs.is_empty()) {
            (Some(r), _) => (*r, "Drop to add to the message"),
            (None, true) => (self.tab_bar_rect, "Drop a folder to open it as a tab"),
            _ => return,
        };
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop_hint")));
        painter.rect_filled(rect, 4, FOCUS.gamma_multiply(0.12));
        painter.rect_stroke(rect, 4, Stroke::new(2.0, FOCUS), egui::StrokeKind::Inside);
        let at = if pane.is_some() { rect.center() } else { pos2(ctx.content_rect().center().x, self.tab_bar_rect.bottom() + 24.0) };
        let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(16.0), Color32::WHITE);
        let label = Rect::from_center_size(at, galley.size() + vec2(24.0, 14.0));
        painter.rect_filled(label, 6, Color32::from_black_alpha(220));
        painter.galley(label.center() - galley.size() / 2.0, galley, Color32::WHITE);
    }

    /// Attaches images and writes every other path into a pane's message box at the cursor,
    /// starting Claude there if the pane is empty. `as_paths` writes image paths too.
    fn add_paths(&mut self, ctx: &egui::Context, target: usize, paths: Vec<PathBuf>, as_paths: bool) {
        /// The API turns away images over 5 MB once base64-encoded; Claude can still open the path.
        const MAX_IMAGE: usize = 3_750_000;
        let tab = &mut self.tabs[self.active];
        tab.focused = target;
        let pane = &mut tab.panes[target];
        // An open /btw chat has the only box; it takes text but no images.
        let side = pane.session.as_mut().filter(|s| s.side_has_input()).and_then(|s| s.side.as_mut());
        let as_paths = as_paths || side.is_some();
        let input_id = pane.input_id.map(|id| if side.is_some() { footer::side_input_id(id) } else { id });
        let mut words = Vec::new();
        for path in paths {
            let media = media_for_path(&path).filter(|_| !as_paths);
            match media.and_then(|m| Some((Img::from_path(&path)?, m))) {
                Some((img, media)) if img.bytes.len() <= MAX_IMAGE => pane.attachments.push((img, media)),
                _ => words.push(format!("\"{}\"", path.display())),
            }
        }
        if !words.is_empty() {
            let text = side.map_or(&mut pane.inp.text, |s| &mut s.text);
            let mut state = input_id.and_then(|id| egui::TextEdit::load_state(ctx, id));
            let len = text.chars().count();
            let cursor = state.as_ref().and_then(|s| s.cursor.char_range()).map_or(len, |r| usize::from(r.primary.index).min(len));
            let at = text.char_indices().nth(cursor).map_or(text.len(), |(b, _)| b);
            let mut insert = words.join(" ");
            if text[..at].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
                insert.insert(0, ' ');
            }
            if !text[at..].starts_with(char::is_whitespace) {
                insert.push(' ');
            }
            text.insert_str(at, &insert);
            if let (Some(id), Some(state)) = (input_id, state.as_mut()) {
                let end = egui::text::CCursor::new(cursor + insert.chars().count());
                state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                state.clone().store(ctx, id);
            }
        }
        if pane.session.is_none() {
            self.apply(target, PaneAction::Start { resume: false }, ctx);
        }
        self.focus_input = true;
        ctx.request_repaint();
    }

    fn tab_bar(&mut self, ui: &mut Ui) {
        let mut select = None;
        let mut add = false;
        let chips_w = |tab: &Tab| if tab.pages() > 1 { tab.pages() as f32 * PAGE_CHIP_W + 4.0 } else { 0.0 };
        self.tab_rects.clear();
        self.tab_bar_rect = ui.max_rect();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let tab_font = FontId::proportional(12.5);
            // Natural tab widths, then a shared cap so the tabs shrink (shortest keep their size) and
            // the "+" button, a free strip to drag the window by, and the window buttons always fit.
            let natural: Vec<f32> = self
                .tabs
                .iter()
                .enumerate()
                .map(|(i, tab)| {
                    let label = format!("{} {}", i + 1, tab.cfg.name);
                    let w = ui.painter().layout_no_wrap(label, tab_font.clone(), Color32::WHITE).size().x;
                    (w + 40.0).max(150.0) + chips_w(tab)
                })
                .collect();
            let mut budget = ui.available_width()
                - CHROME_BTN_W * 3.0
                - DRAG_MIN_W
                - PLUS_W
                - 6.0
                - self.tabs.len() as f32 * ui.spacing().item_spacing.x;
            let mut sorted: Vec<f32> = natural.clone();
            sorted.sort_by(f32::total_cmp);
            let mut left = sorted.len() as f32;
            for w in &sorted {
                if *w <= budget / left {
                    budget -= w;
                    left -= 1.0;
                } else {
                    break;
                }
            }
            let cap = if left > 0.0 { budget / left } else { f32::INFINITY };
            for (i, tab) in self.tabs.iter_mut().enumerate() {
                let active = i == self.active;
                let [r, g, b] = tab.cfg.color;
                let base = Color32::from_rgb(r, g, b);
                let label = format!("{} {}", i + 1, tab.cfg.name);
                let galley = ui.painter().layout_no_wrap(label, tab_font.clone(), Color32::PLACEHOLDER);
                let width = natural[i].min(cap).max(MIN_TAB_W + chips_w(tab));
                let (rect, resp) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click_and_drag());
                self.tab_rects.push(rect);
                // The selected tab stands taller, in full colour under a white cap; the rest sit back.
                let round = CornerRadius { nw: 6, ne: 6, sw: 0, se: 0 };
                let text_color = if active {
                    ui.painter().rect_filled(rect, round, Color32::WHITE);
                    ui.painter().rect_filled(rect.with_min_y(rect.top() + 3.0), CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 }, base);
                    Color32::WHITE
                } else {
                    let (fade, text) = if resp.hovered() { (0.45, 0xd8) } else { (0.25, 0x9a) };
                    ui.painter().rect_filled(rect.with_min_y(rect.top() + 5.0), round, base.gamma_multiply(fade));
                    Color32::from_gray(text)
                };
                // Tabs double as the title bar: dragging one moves the window.
                if resp.drag_started_by(egui::PointerButton::Primary) {
                    ui.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                let mut text_x = rect.left() + 12.0;
                if tab.busy() {
                    ui.painter().circle_filled(pos2(text_x + 3.0, rect.center().y), 3.5, ACCENT);
                    text_x += 12.0;
                } else if tab.unseen() {
                    ui.painter().circle_filled(pos2(text_x + 3.0, rect.center().y), 3.5, DONE);
                    text_x += 12.0;
                }
                let chips_left = rect.right() - 6.0 - chips_w(tab);
                let text_clip = Rect::from_min_max(rect.min, pos2(chips_left - 4.0, rect.bottom()));
                ui.painter()
                    .with_clip_rect(text_clip.intersect(ui.clip_rect()))
                    .galley(pos2(text_x, rect.center().y - galley.size().y / 2.0), galley, text_color);
                let mut on_page = None;
                if tab.pages() > 1 {
                    for page in 0..tab.pages() {
                        let left = chips_left + page as f32 * PAGE_CHIP_W;
                        let chip = Rect::from_min_size(pos2(left, rect.top() + 3.0), vec2(PAGE_CHIP_W, rect.height() - 3.0));
                        let over = |p: Option<egui::Pos2>| p.is_some_and(|p| chip.contains(p));
                        if over(resp.interact_pointer_pos()) {
                            on_page = Some(page);
                        }
                        let shown = page == tab.page();
                        let box_rect = Rect::from_center_size(chip.center(), vec2(PAGE_CHIP_W - 2.0, 18.0));
                        if shown || over(resp.hover_pos()) {
                            ui.painter().rect_filled(box_rect, 3, Color32::from_black_alpha(if shown { 120 } else { 60 }));
                        }
                        let panes = &tab.panes[page * PAGE..(page + 1) * PAGE];
                        let color = if shown { text_color } else { text_color.gamma_multiply(0.75) };
                        ui.painter().text(box_rect.center(), Align2::CENTER_CENTER, page + 1, FontId::proportional(11.5), color);
                        let dot = if panes.iter().any(Pane::working) {
                            Some(ACCENT)
                        } else if panes.iter().any(|p| p.session.as_ref().is_some_and(|s| s.unseen)) {
                            Some(DONE)
                        } else {
                            None
                        };
                        if let Some(c) = dot {
                            ui.painter().circle_filled(box_rect.right_top() + vec2(-3.0, 3.0), 2.5, c);
                        }
                    }
                }
                if let Some(page) = on_page.filter(|_| resp.clicked()) {
                    tab.set_page(page);
                    select = Some(i);
                } else if resp.double_clicked() {
                    self.settings = Some((i, tab.cfg.clone()));
                    select = Some(i);
                } else if resp.clicked() {
                    select = Some(i);
                }
                resp.on_hover_text(tab.cfg.cwd.display().to_string()).context_menu(|ui| {
                    if ui.button("Add page").on_hover_text("Four more panes in this folder").clicked() {
                        tab.add_page();
                        select = Some(i);
                        ui.close();
                    }
                    if tab.pages() > 1 {
                        let remove = ui.add_enabled(tab.can_remove_page(), egui::Button::new("Remove page"));
                        let remove = remove.on_hover_text("Removes four empty panes; open ones stay");
                        if remove.on_disabled_hover_text("Close some panes first: the open ones wouldn't fit on one page fewer").clicked() {
                            tab.remove_page();
                            self.dirty = true;
                            ui.close();
                        }
                    }
                    if ui.button("Tab settings…").clicked() {
                        self.settings = Some((i, tab.cfg.clone()));
                        ui.close();
                    }
                });
            }
            ui.add_space(6.0);
            let plus = egui::Button::new(RichText::new("+").size(18.0)).frame(false);
            if ui.add_sized(vec2(PLUS_W - ui.spacing().item_spacing.x, 30.0), plus).on_hover_text("New tab (Ctrl+T)").clicked() {
                add = true;
            }
            let ctrl_w = CHROME_BTN_W * 3.0;
            let rest = ui.available_rect_before_wrap();
            let bar = ui.max_rect();
            let drag_rect = Rect::from_min_max(pos2(rest.left(), bar.top()), pos2(rest.right() - ctrl_w, bar.bottom()));
            let drag = ui.interact(drag_rect, ui.scope_id().with("titlebar"), Sense::click_and_drag());
            let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
            if drag.double_clicked() {
                ui.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
            } else if drag.drag_started() {
                ui.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if self.updater.as_ref().is_some_and(|w| w.ready()) && self.handing_off.is_none() {
                self.update_badge(ui, pos2(rest.right() - ctrl_w - 8.0, bar.center().y));
            }
            let mut x = rest.right() - ctrl_w;
            let icons = [ChromeIcon::Minimise, if maximized { ChromeIcon::Restore } else { ChromeIcon::Maximise }, ChromeIcon::Close];
            for icon in icons {
                let r = Rect::from_min_max(pos2(x, bar.top()), pos2(x + CHROME_BTN_W, bar.bottom()));
                x += CHROME_BTN_W;
                if window_button(ui, r, icon) {
                    let cmd = match icon {
                        ChromeIcon::Minimise => egui::ViewportCommand::Minimized(true),
                        ChromeIcon::Close => {
                            log!("close: title-bar close button clicked");
                            egui::ViewportCommand::Close
                        }
                        _ => egui::ViewportCommand::Maximized(!maximized),
                    };
                    ui.send_viewport_cmd(cmd);
                }
            }
        });
        if add {
            self.add_tab();
        }
        if let Some(i) = select {
            self.active = i;
            self.focus_input = true;
            self.dirty = true;
        }
    }

    /// "Update ready" note right-aligned at `right`, explaining what the restart waits for.
    fn update_badge(&mut self, ui: &mut Ui, right: egui::Pos2) {
        let blockers = self.update_blockers();
        let label = if self.update_now && blockers.is_empty() { "⟳ Updating…" } else { "⟳ Update ready" };
        let galley = ui.painter().layout_no_wrap(label.into(), FontId::proportional(12.5), DONE);
        let rect = Rect::from_min_size(pos2(right.x - galley.size().x, right.y - galley.size().y / 2.0), galley.size()).expand(4.0);
        let resp = ui.interact(rect, ui.scope_id().with("update-badge"), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(rect, 4, Color32::from_white_alpha(12));
        }
        ui.painter().galley(rect.min + vec2(4.0, 4.0), galley, DONE);
        let tip = if blockers.is_empty() {
            "A new build is ready. Claude Grid restarts into it when you pause; sessions resume where they were.\nClick to restart now.".to_string()
        } else {
            format!("A new build is ready. Waiting for:\n• {}\n\nNothing is interrupted: it installs once these finish.", blockers.join("\n• "))
        };
        if resp.on_hover_text(tip).clicked() {
            self.update_now = true;
        }
    }

    fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        self.tabs.remove(i);
        if i < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        self.dirty = true;
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some((i, edit)) = self.settings.as_mut() else { return };
        let i = *i;
        let mut save = false;
        let mut cancel = false;
        let mut close_tab = false;
        let mut open = true;
        let mut move_to = None;
        let count = self.tabs.len();
        egui::Window::new("Tab settings")
            .collapsible(false)
            .resizable(false)
            .default_width(520.0)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .open(&mut open)
            .show(ctx, |ui| {
                egui::Grid::new("tab_settings").num_columns(2).spacing(vec2(12.0, 10.0)).show(ui, |ui| {
                    ui.label("Name");
                    ui.add(egui::TextEdit::singleline(&mut edit.name).desired_width(360.0));
                    ui.end_row();

                    ui.label("Position");
                    ui.horizontal(|ui| {
                        if ui.add_enabled(i > 0, egui::Button::new("First")).on_hover_text("Move to start").clicked() {
                            move_to = Some(0);
                        }
                        if ui.add_enabled(i > 0, egui::Button::new("← Left")).on_hover_text("Move left").clicked() {
                            move_to = Some(i - 1);
                        }
                        ui.label(format!("{} of {}", i + 1, count));
                        if ui.add_enabled(i + 1 < count, egui::Button::new("Right →")).on_hover_text("Move right").clicked() {
                            move_to = Some(i + 1);
                        }
                        if ui.add_enabled(i + 1 < count, egui::Button::new("Last")).on_hover_text("Move to end").clicked() {
                            move_to = Some(count - 1);
                        }
                    });
                    ui.end_row();

                    ui.label("Folder");
                    ui.horizontal(|ui| {
                        let mut path = edit.cwd.display().to_string();
                        if ui.add(egui::TextEdit::singleline(&mut path).desired_width(260.0)).changed() {
                            edit.cwd = PathBuf::from(path);
                        }
                        if ui.button("Browse…").clicked() {
                            if let Some(dir) = rfd::FileDialog::new().set_directory(&edit.cwd).pick_folder() {
                                edit.cwd = dir;
                            }
                        }
                        if ui.button("Open").on_hover_text("Open in Explorer").clicked() {
                            let _ = std::process::Command::new("explorer.exe").arg(&edit.cwd).spawn();
                        }
                    });
                    ui.end_row();
                    if !edit.cwd.is_dir() {
                        ui.label("");
                        ui.label(RichText::new("That folder doesn't exist").small().color(view::RED));
                        ui.end_row();
                    }

                    ui.label("Colour");
                    ui.horizontal(|ui| {
                        for c in PALETTE {
                            let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                            ui.painter().rect_filled(r, 3, Color32::from_rgb(c[0], c[1], c[2]));
                            if edit.color == c {
                                ui.painter().rect_stroke(r, 3, Stroke::new(2.0, Color32::WHITE), egui::StrokeKind::Outside);
                            }
                            if resp.clicked() {
                                edit.color = c;
                            }
                        }
                        ui.color_edit_button_srgb(&mut edit.color);
                    });
                    ui.end_row();

                    ui.label("Claude options");
                    ui.add(
                        egui::TextEdit::singleline(&mut edit.args)
                            .desired_width(360.0)
                            .hint_text("e.g. --model opus --add-dir C:\\Other"),
                    );
                    ui.end_row();
                    ui.label("");
                    ui.label(
                        RichText::new(format!("Always added for every pane: {}", self.claude_args.join(" ")))
                            .small()
                            .color(DIM),
                    );
                    ui.end_row();

                    ui.label("Prompt history");
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{} prompts shared by this tab's panes", edit.history.len())).small());
                        if ui.small_button("Clear").clicked() {
                            edit.history.clear();
                        }
                    });
                    ui.end_row();
                });
                ui.add_space(8.0);
                ui.label(RichText::new("Folder and Claude options apply to Claudes started after saving.").small().color(DIM));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() || ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift) {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        cancel = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(RichText::new("Close tab").color(view::RED));
                        if ui.add(btn).on_hover_text("Close this tab and its panes").clicked() {
                            close_tab = true;
                        }
                    });
                });
            });
        if close_tab {
            self.settings = None;
            self.close_tab(i);
            return;
        }
        if let Some(to) = move_to.filter(|&to| to != i && to < self.tabs.len()) {
            // Reorder right away (not on Save) so the tab bar shows the new spot while the window is open.
            let active_id = self.tabs.get(self.active).map(|t| t.cfg.id);
            let tab = self.tabs.remove(i);
            self.tabs.insert(to, tab);
            if let Some(id) = active_id {
                self.active = self.tabs.iter().position(|t| t.cfg.id == id).unwrap_or(self.active);
            }
            if let Some((idx, _)) = self.settings.as_mut() {
                *idx = to;
            }
            self.dirty = true;
            return;
        }
        if save {
            if let Some((_, edit)) = self.settings.take() {
                if let Some(tab) = self.tabs.get_mut(i) {
                    if tab.cfg.cwd != edit.cwd {
                        tab.recent_at = None;
                    }
                    tab.cfg = TabConfig { sessions: tab.cfg.sessions.clone(), ..edit };
                    self.dirty = true;
                }
            }
        } else if cancel || !open {
            self.settings = None;
        }
    }

    fn add_tab(&mut self) {
        let Some(dir) = rfd::FileDialog::new().set_title("Folder for the new tab").pick_folder() else { return };
        self.open_tab(&dir);
    }

    fn open_tab(&mut self, dir: &std::path::Path) {
        let cfg = new_tab_config(dir, self.tabs.len());
        self.tabs.push(Tab::new(cfg));
        self.active = self.tabs.len() - 1;
        self.focus_input = true;
        self.dirty = true;
    }

    fn grid(&mut self, ui: &mut Ui) -> Vec<(usize, Rect)> {
        let area = ui.available_rect_before_wrap();
        if self.tabs.is_empty() {
            self.empty_state(ui, area);
            return Vec::new();
        }
        let tab = &self.tabs[self.active];
        let rects: Vec<(usize, Rect)> = match tab.zoomed {
            Some(z) => vec![(z, area)],
            None => {
                let w = (area.width() - GAP) / 2.0;
                let h = (area.height() - GAP) / 2.0;
                let first = tab.page() * PAGE;
                (0..PAGE)
                    .map(|i| {
                        let x = area.left() + (i % 2) as f32 * (w + GAP);
                        let y = area.top() + (i / 2) as f32 * (h + GAP);
                        (first + i, Rect::from_min_size(pos2(x, y), vec2(w, h)))
                    })
                    .collect()
            }
        };

        let clicked_at = ui.input(|i| if i.pointer.any_pressed() { i.pointer.interact_pos() } else { None });
        let released_at = ui.input(|i| if i.pointer.any_click() { i.pointer.interact_pos() } else { None });
        let mut actions = Vec::new();
        for &(i, rect) in &rects {
            if clicked_at.is_some_and(|p| rect.contains(p)) {
                if let Some(s) = self.tabs[self.active].panes[i].session.as_mut() {
                    s.unseen = false;
                }
            }
            if clicked_at.is_some_and(|p| rect.contains(p)) && i != self.tabs[self.active].focused {
                actions.push((i, PaneAction::Focus));
            }
            if released_at.is_some_and(|p| rect.contains(p)) {
                self.click_refocus = true;
            }
            let tab = &self.tabs[self.active];
            let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(("pane", tab.cfg.id, tab.panes[i].slot)));
            child.set_clip_rect(rect);
            let tab = &mut self.tabs[self.active];
            let before = (tab.cfg.history.len(), tab.cfg.history.last().cloned());
            std::mem::swap(&mut tab.panes[i].inp.history, &mut tab.cfg.history);
            let action = self.pane_ui(&mut child, i, rect);
            let tab = &mut self.tabs[self.active];
            std::mem::swap(&mut tab.panes[i].inp.history, &mut tab.cfg.history);
            if tab.cfg.history.len() > 500 {
                let extra = tab.cfg.history.len() - 500;
                tab.cfg.history.drain(..extra);
            }
            if (tab.cfg.history.len(), tab.cfg.history.last().cloned()) != before {
                self.dirty = true;
            }
            if let Some(a) = action {
                actions.push((i, a));
            }
        }
        ui.allocate_rect(area, Sense::hover());

        for (i, action) in actions {
            self.apply(i, action, ui.ctx());
        }
        rects
    }

    fn empty_state(&mut self, ui: &mut Ui, area: Rect) {
        let resp = ui.interact(area, ui.scope_id().with("empty_add_tab"), Sense::click());
        let enter = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        let color = if resp.hovered() { ACCENT } else { Color32::from_gray(0xbb) };
        ui.painter().text(area.center() - vec2(0.0, 14.0), Align2::CENTER_CENTER, "+  Click to add a tab", FontId::monospace(18.0), color);
        ui.painter().text(
            area.center() + vec2(0.0, 14.0),
            Align2::CENTER_CENTER,
            "pick a folder, or drop one here; its four panes run Claude there · Ctrl+T or + also add tabs",
            FontId::monospace(12.0),
            DIM,
        );
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() || enter {
            self.add_tab();
        }
    }

    fn apply(&mut self, i: usize, action: PaneAction, ctx: &egui::Context) {
        let mut args = self.claude_args.clone();
        let tab = &mut self.tabs[self.active];
        args.extend(tab.cfg.args.split_whitespace().map(str::to_string));
        match action {
            PaneAction::Focus => {
                tab.focused = i;
                self.focus_input = true;
            }
            PaneAction::ResumeId(id) => {
                tab.panes[i].saved_id = Some(id);
                self.apply(i, PaneAction::Start { resume: true }, ctx);
            }
            PaneAction::Start { resume } => {
                let pane = &mut tab.panes[i];
                let id = if resume { pane.saved_id.clone().filter(|id| transcript_exists(id)) } else { None };
                // Named by slot, not position, so it stays unique in the tab as panes get sorted.
                let instance = PANE_LABELS.get(pane.slot).map_or_else(|| format!("p{}", pane.slot + 1), |l| l.to_string());
                let env = [
                    ("CLAUDE_TAB".to_string(), format!("{}-{}", self.active + 1, tab.cfg.name.replace(' ', ""))),
                    ("CLAUDE_INSTANCE".to_string(), instance),
                ];
                let mut session = Session::spawn(&tab.cfg.cwd, id.as_deref(), &args, &env, ctx);
                if let Some(text) = pane.inp.pending_send.take() {
                    session.send(text, std::mem::take(&mut pane.attachments));
                }
                pane.session = Some(session);
                pane.md = CommonMarkCache::default();
                pane.heights = view::HeightCache::default();
                pane.derived = None;
                pane.seen_sends = 0;
                tab.focused = i;
                self.focus_input = true;
                self.dirty = true;
            }
            PaneAction::Jump(entry) => {
                let pane = &mut tab.panes[i];
                pane.jump = Some(view::Jump { entry, at: std::time::Instant::now(), scrolled: false });
                pane.popup = None;
            }
            PaneAction::ToggleZoom => {
                tab.focused = i;
                tab.zoomed = if tab.zoomed.is_some() { None } else { Some(i) };
                self.focus_input = true;
            }
            PaneAction::Stop => {
                let pane = &mut tab.panes[i];
                if let Some(mut s) = pane.session.take() {
                    let used = s.entries.iter().any(|e| matches!(e, Entry::User { .. }));
                    if used {
                        pane.saved_id = s.session_id.clone();
                    }
                    s.kill();
                }
                pane.popup = None;
                pane.inp.model_picker = false;
                pane.inp.help = false;
                if tab.zoomed == Some(i) {
                    tab.zoomed = None;
                }
                self.dirty = true;
            }
        }
    }

    fn pane_ui(&mut self, ui: &mut Ui, i: usize, rect: Rect) -> Option<PaneAction> {
        let tab_index = self.active;
        let settings_closed = self.settings.is_none();
        let tab = &mut self.tabs[tab_index];
        let focused = tab.focused == i;
        let zoomed = tab.zoomed == Some(i);

        let tab_id = tab.cfg.id;
        let tab_cwd = tab.cfg.cwd.clone();
        let pane = &mut tab.panes[i];
        let tint = pane.inp.color.filter(|_| pane.session.is_some());
        let done = pane.session.as_ref().is_some_and(|s| s.unseen && s.status != Status::Busy && s.pending.is_empty());
        let stroke = match (focused, tint) {
            _ if done => Stroke::new(2.0, DONE),
            (true, Some(c)) => Stroke::new(2.0, c),
            (true, None) => Stroke::new(1.5, FOCUS),
            (false, Some(c)) => Stroke::new(1.0, c.gamma_multiply(0.5)),
            (false, None) => Stroke::new(1.0, BORDER),
        };
        ui.painter().rect_filled(rect, 4, PANE_BG);
        ui.painter().rect_stroke(rect, 4, stroke, egui::StrokeKind::Inside);
        let badge = pane.session.as_ref().and_then(|s| {
            if !s.pending.is_empty() && !focused {
                Some(ACCENT)
            } else if s.unseen {
                Some(DONE)
            } else {
                None
            }
        });
        if let Some(color) = badge {
            let at = pos2(rect.left() + 16.0, rect.top() + 1.0);
            ui.painter().circle_filled(at, 6.0, PANE_BG);
            ui.painter().circle_filled(at, 4.0, color);
        }

        let inner = rect.shrink(6.0);
        let mut ui = ui.new_child(UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));

        let Some(session) = pane.session.as_mut() else {
            let body = inner;
            let resp = ui.interact(body, ui.scope_id().with("start"), Sense::click());
            let hover = resp.hovered();
            if hover && pane.inp.resume_sel == 0 {
                ui.painter().rect_filled(rect.shrink(1.0), 4, Color32::from_rgb(0x17, 0x1b, 0x22));
            }
            ui.painter().text(
                body.left_top() + vec2(4.0, 2.0),
                Align2::LEFT_TOP,
                format!("{}  ·  {}", place(i), tab_cwd.display()),
                FontId::monospace(12.0),
                DIM,
            );
            let sel_now = pane.inp.resume_sel;
            let cta_color = if hover && sel_now == 0 || focused && sel_now == 0 { view::ACCENT } else { Color32::from_gray(0xbb) };
            let cta_y = body.top() + (body.height() * 0.22).clamp(40.0, 140.0);
            ui.painter().text(
                pos2(body.center().x, cta_y),
                Align2::CENTER_CENTER,
                "+  Click anywhere here for a new Claude",
                FontId::monospace(17.0),
                cta_color,
            );
            ui.painter().text(
                pos2(body.center().x, cta_y + 24.0),
                Align2::CENTER_CENTER,
                "or press Enter · ↑↓ to pick a conversation below, Enter to continue it",
                FontId::monospace(12.0),
                DIM,
            );
            let mut chosen: Option<String> = None;
            let recent = self.tabs[tab_index].recent_sessions(ui.ctx());
            let pane = &mut self.tabs[tab_index].panes[i];
            let list_top = cta_y + 52.0;
            let list_rect = Rect::from_min_max(pos2(body.left() + 12.0, list_top), pos2(body.right() - 12.0, body.bottom() - 4.0));
            if list_rect.height() > 40.0 {
                ui.painter().text(list_rect.left_top(), Align2::LEFT_TOP, "Recent conversations in this folder", FontId::monospace(12.5), Color32::from_gray(0xaa));
                let mut y = list_rect.top() + 22.0;
                let mut row_ids: Vec<String> = Vec::new();
                let mut items: Vec<crate::session::PastSession> = recent.unwrap_or_default();
                if let Some(last) = pane.saved_id.as_deref() {
                    if let Some(pos) = items.iter().position(|s| s.id == last) {
                        let s = items.remove(pos);
                        items.insert(0, s);
                    }
                }
                for s in items {
                    if y + 34.0 > list_rect.bottom() {
                        break;
                    }
                    let row = Rect::from_min_size(pos2(list_rect.left(), y), vec2(list_rect.width(), 34.0));
                    let r = ui.interact(row, ui.scope_id().with(("recent", &s.id)), Sense::click());
                    row_ids.push(s.id.clone());
                    let k = row_ids.len();
                    if r.hovered() && footer::mouse_moved(&ui) {
                        pane.inp.resume_sel = k;
                    }
                    if pane.inp.resume_sel == k {
                        ui.painter().rect_filled(row, 3, Color32::from_rgb(0x26, 0x3a, 0x5c));
                    }
                    let last_here = pane.saved_id.as_deref() == Some(s.id.as_str());
                    let head = if s.title.is_empty() { s.prompt.clone() } else { s.title.clone() };
                    let head = if last_here { format!("↻ {head}   (last in this pane)") } else { head };
                    let p = ui.painter().with_clip_rect(row);
                    p.text(row.left_top() + vec2(6.0, 2.0), Align2::LEFT_TOP, head, FontId::monospace(13.0), if last_here { Color32::WHITE } else { Color32::from_gray(0xd0) });
                    p.text(
                        row.left_top() + vec2(6.0, 18.0),
                        Align2::LEFT_TOP,
                        if s.title.is_empty() { footer::ago(s.modified) } else { format!("{} · {}", footer::ago(s.modified), s.prompt.chars().take(160).collect::<String>()) },
                        FontId::monospace(11.0),
                        DIM,
                    );
                    if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        chosen = Some(s.id.clone());
                    }
                    y += 36.0;
                }
                if focused && settings_closed {
                    let n = row_ids.len();
                    let (up, down, enter) = ui.input_mut(|i| {
                        (
                            i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                            i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                            i.consume_key(egui::Modifiers::NONE, Key::Enter),
                        )
                    });
                    if down {
                        pane.inp.resume_sel = (pane.inp.resume_sel + 1).min(n);
                    }
                    if up {
                        pane.inp.resume_sel = pane.inp.resume_sel.saturating_sub(1);
                    }
                    if enter {
                        let k = pane.inp.resume_sel;
                        pane.inp.resume_sel = 0;
                        if k == 0 || k > n {
                            return Some(PaneAction::Start { resume: false });
                        }
                        chosen = Some(row_ids[k - 1].clone());
                    }
                }
            }
            if let Some(id) = chosen {
                return Some(PaneAction::ResumeId(id));
            }
            let enter = focused && settings_closed && ui.input(|inp| inp.key_pressed(Key::Enter));
            if resp.hovered() && footer::mouse_moved(&ui) {
                let over_row = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| p.y > list_top + 20.0);
                if !over_row {
                    pane.inp.resume_sel = 0;
                }
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() || enter {
                return Some(PaneAction::Start { resume: false });
            }
            return overlay_controls(&mut ui, inner, zoomed, false, None, None, None, None, &mut pane.popup);
        };

        let input_id = ui.scope_id().with(("input", tab_id, pane.slot));
        pane.input_id = Some(input_id);
        let fh_id = ui.scope_id().with(("footer_h", tab_id, pane.slot));
        let footer_h: f32 = ui.data(|d| d.get_temp(fh_id).unwrap_or(48.0));
        let scroll_h = (inner.height() - footer_h - 6.0).max(40.0);
        let verbose = pane.inp.verbose;
        let scroll_down = pane.seen_sends != session.sends;
        pane.seen_sends = session.sends;
        let transcript = egui::ScrollArea::vertical()
            .id_salt(("scroll", tab_id, pane.slot))
            .max_height(scroll_h)
            .min_scrolled_height(scroll_h)
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(&mut ui, |ui| {
                let above = view::transcript(ui, session, &mut pane.md, &mut self.lightbox, verbose, &mut pane.jump, &mut pane.heights);
                ui.add_space(8.0);
                if scroll_down {
                    ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                    ui.ctx().request_repaint();
                }
                above
            });
        self.transcript_rects.push(transcript.inner_rect);
        let at_bottom = transcript.state.clamped_offset().y + transcript.inner_rect.height() >= transcript.content_size.y - 4.0;
        if let Some(entry) = transcript.inner.filter(|_| !at_bottom) {
            if view::sticky_prompt(&mut ui, transcript.inner_rect, session, entry) {
                pane.jump = Some(view::Jump { entry, at: std::time::Instant::now(), scrolled: false });
            }
        }

        let footer_rect = Rect::from_min_max(pos2(inner.left(), inner.top() + scroll_h + 6.0), inner.max);
        let mut fui = ui.new_child(UiBuilder::new().max_rect(footer_rect).layout(egui::Layout::top_down(egui::Align::Min)));
        let fa = footer::footer(
            &mut fui,
            FooterCtx {
                inp: &mut pane.inp,
                attachments: &mut pane.attachments,
                session,
                md: &mut pane.md,
                focused,
                focus_request: &mut self.focus_input,
                input_id,
            },
        );
        let used = fui.min_rect().height();
        if (used - footer_h).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(fh_id, used));
            ui.ctx().request_discard("footer height changed");
        }

        if session.status == Status::Exited && session.entries.iter().any(|e| matches!(e, Entry::User { .. })) {
            if let Some(id) = session.session_id.clone().filter(|id| transcript_exists(id)) {
                pane.saved_id = Some(id);
            }
        }
        let key = (session.rev, session.entries.len(), session.status);
        if pane.derived.as_ref().is_none_or(|d| d.key != key) {
            pane.derived = Some(Derived { key, agents: agent_list(session), artifacts: artifact_list(session), feed: feed::collect(session) });
        }
        let remote = session.remote_url.clone();
        let d = pane.derived.as_ref().expect("derived lists were just built");
        let overlay = overlay_controls(&mut ui, inner, zoomed, true, Some(&d.agents), Some(&d.artifacts), Some(&d.feed), remote.as_deref(), &mut pane.popup);
        match fa {
            Some(FooterAction::Clear) => Some(PaneAction::Start { resume: false }),
            Some(FooterAction::Resume) => Some(PaneAction::Start { resume: true }),
            Some(FooterAction::ResumeId(id)) => Some(PaneAction::ResumeId(id)),
            Some(FooterAction::Stop) => Some(PaneAction::Stop),
            None => overlay,
        }
    }
}

struct AgentInfo {
    title: String,
    kind: String,
    steps: Vec<String>,
    running: bool,
}

fn agent_list(session: &Session) -> Vec<AgentInfo> {
    session
        .entries
        .iter()
        .filter_map(|e| match e {
            Entry::Tool { name, input, result, children, .. } if name == "Agent" || name == "Task" => Some(AgentInfo {
                title: input.get("description").and_then(|v| v.as_str()).unwrap_or("agent").to_string(),
                kind: input.get("subagent_type").and_then(|v| v.as_str()).unwrap_or("general-purpose").to_string(),
                steps: children.iter().map(|c| format!("{}({})", c.name, view::tool_summary(&c.name, &c.input))).collect(),
                running: result.is_none() && session.status != Status::Exited,
            }),
            _ => None,
        })
        .collect()
}

fn artifact_list(session: &Session) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let push = |title: String, url: String, out: &mut Vec<(String, String)>| {
        if !out.iter().any(|(_, u)| *u == url) {
            out.push((title, url));
        }
    };
    for e in &session.entries {
        match e {
            Entry::Tool { name, input, result: Some(r), .. } if name.to_lowercase().contains("artifact") && !r.is_error => {
                let title = input.get("title").and_then(|v| v.as_str()).unwrap_or("Artifact").to_string();
                for url in view::find_urls(&r.text).into_iter().filter(|u| u.contains("claude.ai")) {
                    push(title.clone(), url, &mut out);
                }
            }
            Entry::Text { text, .. } => {
                for url in view::find_urls(text).into_iter().filter(|u| u.contains("claude.ai") && u.contains("artifact")) {
                    push("Artifact".into(), url, &mut out);
                }
            }
            _ => {}
        }
    }
    out
}

fn overlay_controls(
    ui: &mut Ui,
    inner: Rect,
    zoomed: bool,
    has_session: bool,
    agents: Option<&[AgentInfo]>,
    artifacts: Option<&[(String, String)]>,
    feed: Option<&[feed::FeedItem]>,
    remote: Option<&str>,
    popup: &mut Option<Badge>,
) -> Option<PaneAction> {
    let mut action = None;
    let hovered = ui.rect_contains_pointer(inner.expand(6.0));
    let mut x = inner.right();
    let y = inner.top();
    let mut button = |ui: &mut Ui, w: f32, salt: &str| -> (Rect, egui::Response) {
        x -= w;
        let r = Rect::from_min_size(pos2(x, y), vec2(w, 20.0));
        x -= 3.0;
        let resp = ui.interact(r, ui.scope_id().with(("ov", salt)), Sense::click());
        let fill = if resp.hovered() { Color32::from_gray(0x30) } else { Color32::from_rgba_unmultiplied(0x16, 0x16, 0x16, 230) };
        ui.painter().rect_filled(r, 4, fill);
        (r, resp)
    };
    if has_session && hovered {
        let (r, resp) = button(ui, 22.0, "close");
        paint_icon(ui, r, ChromeIcon::Close, resp.hovered(), 0.8);
        if resp.on_hover_text("End this Claude (resumable)").clicked() {
            action = Some(PaneAction::Stop);
        }
    }
    if hovered {
        let (r, resp) = button(ui, 22.0, "max");
        paint_icon(ui, r, if zoomed { ChromeIcon::Restore } else { ChromeIcon::Maximise }, resp.hovered(), 0.8);
        if resp.on_hover_text(if zoomed { "Restore (Shift+Alt+Z)" } else { "Maximise (Shift+Alt+Z)" }).clicked() {
            action = Some(PaneAction::ToggleZoom);
        }
    }

    let mut badge_rects = Vec::new();
    if let Some(url) = remote {
        let (r, resp) = button(ui, 30.0, "remote");
        ui.painter().text(r.center(), Align2::CENTER_CENTER, "RC", FontId::monospace(11.5), view::GREEN);
        if resp.on_hover_text(format!("Remote Control on: {url}\nClick to open")).clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }
    if let Some(arts) = artifacts.filter(|a| !a.is_empty()) {
        let label = format!("◈ {}", arts.len());
        let (r, resp) = button(ui, 44.0, "artifacts");
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::monospace(12.5), Color32::from_rgb(0x6c, 0xb6, 0xff));
        if resp.on_hover_text("Artifacts").clicked() {
            *popup = if *popup == Some(Badge::Artifacts) { None } else { Some(Badge::Artifacts) };
        }
        badge_rects.push((Badge::Artifacts, r));
    }
    if let Some(items) = feed.filter(|f| !f.is_empty()) {
        let (r, resp) = button(ui, 44.0, "feed");
        ui.painter().text(r.center(), Align2::CENTER_CENTER, format!("≡ {}", items.len()), FontId::monospace(12.5), Color32::from_gray(0xc8));
        if resp.on_hover_text("Prompts, images and artifacts — click one to jump to it").clicked() {
            *popup = if *popup == Some(Badge::Feed) { None } else { Some(Badge::Feed) };
        }
        badge_rects.push((Badge::Feed, r));
    }
    if let Some(ags) = agents.filter(|a| !a.is_empty()) {
        let running = ags.iter().filter(|a| a.running).count();
        let (label, color) = if running > 0 { (format!("⧉ {running}"), ACCENT) } else { (format!("⧉ {}", ags.len()), DIM) };
        let (r, resp) = button(ui, 44.0, "agents");
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::monospace(12.5), color);
        let tip = if running > 0 { format!("{running} agents working") } else { format!("{} agents finished", ags.len()) };
        if resp.on_hover_text(tip).clicked() {
            *popup = if *popup == Some(Badge::Agents) { None } else { Some(Badge::Agents) };
        }
        badge_rects.push((Badge::Agents, r));
    }

    let Some(which) = *popup else { return action };
    let Some(&(_, anchor)) = badge_rects.iter().find(|(b, _)| *b == which) else {
        *popup = None;
        return action;
    };
    let width = (inner.width() * 0.8).min(520.0);
    let area = egui::Area::new(ui.scope_id().with(("popup", which as u8)))
        .order(egui::Order::Foreground)
        .fixed_pos(pos2((anchor.right() - width).max(inner.left()), anchor.bottom() + 4.0))
        .show(ui.ctx(), |ui| {
            Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width(width);
                if which == Badge::Feed {
                    if let Some(entry) = feed::list_ui(ui, feed.unwrap_or_default(), inner.height() * 0.7) {
                        action = Some(PaneAction::Jump(entry));
                    }
                    return;
                }
                egui::ScrollArea::vertical().max_height(inner.height() * 0.7).show(ui, |ui| match which {
                    Badge::Agents => {
                        for a in agents.unwrap_or_default() {
                            let (dot, color) = if a.running { ("●", ACCENT) } else { ("●", view::GREEN) };
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(dot).color(color));
                                ui.label(RichText::new(&a.title).strong());
                                ui.label(RichText::new(format!("{} · {} tool uses", a.kind, a.steps.len())).small().color(DIM));
                            });
                            for st in a.steps.iter().rev().take(if a.running { 5 } else { 2 }).rev() {
                                ui.add(egui::Label::new(RichText::new(format!("   ⎿ {st}")).monospace().small().color(DIM)).truncate());
                            }
                            ui.add_space(4.0);
                        }
                    }
                    Badge::Feed => {}
                    Badge::Artifacts => {
                        for (title, url) in artifacts.unwrap_or_default() {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("◈").color(Color32::from_rgb(0x6c, 0xb6, 0xff)));
                                if ui.link(RichText::new(title).strong()).on_hover_text(url).clicked() {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                                }
                            });
                            ui.label(RichText::new(url).small().color(DIM));
                            ui.add_space(4.0);
                        }
                    }
                });
            });
        });
    if area.response.clicked_elsewhere() && !badge_rects.iter().any(|(_, r)| ui.input(|i| i.pointer.interact_pos().is_some_and(|p| r.contains(p)))) {
        *popup = None;
    }
    action
}

fn take_key(ctx: &egui::Context, key: Key, pred: impl Fn(Modifiers) -> bool) -> bool {
    ctx.input_mut(|i| {
        let before = i.events.len();
        i.events.retain(|e| !matches!(e, egui::Event::Key { key: k, pressed: true, modifiers, .. } if *k == key && pred(*modifiers)));
        let hit = i.events.len() != before;
        if hit {
            let name = key.name();
            i.events.retain(|e| match e {
                egui::Event::Key { key: k, pressed: false, .. } => *k != key,
                egui::Event::Text(t) => !t.eq_ignore_ascii_case(name),
                _ => true,
            });
        }
        hit
    })
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum ChromeIcon {
    Minimise,
    Maximise,
    Restore,
    Close,
}

fn window_button(ui: &mut Ui, rect: Rect, icon: ChromeIcon) -> bool {
    let resp = ui.interact(rect, ui.scope_id().with(("winbtn", icon as u8)), Sense::click());
    paint_icon(ui, rect, icon, resp.hovered(), 1.0);
    resp.clicked()
}

fn paint_icon(ui: &mut Ui, rect: Rect, icon: ChromeIcon, hovered: bool, k: f32) {
    if hovered {
        let bg = if matches!(icon, ChromeIcon::Close) { Color32::from_rgb(0xc4, 0x2b, 0x1c) } else { Color32::from_white_alpha(28) };
        ui.painter().rect_filled(rect, 0, bg);
    }
    let v = |x: f32, y: f32| vec2(x * k, y * k);
    let c = rect.center();
    let col = if hovered { Color32::WHITE } else { Color32::from_gray(0xb0) };
    let s = Stroke::new(1.2, col);
    let p = ui.painter();
    match icon {
        ChromeIcon::Minimise => {
            p.line_segment([c + v(-5.0, 0.0), c + v(5.0, 0.0)], s);
        }
        ChromeIcon::Maximise => {
            p.rect_stroke(Rect::from_center_size(c, Vec2::splat(9.0 * k)), 0, s, egui::StrokeKind::Middle);
        }
        ChromeIcon::Restore => {
            p.rect_stroke(Rect::from_center_size(c + v(-1.5, 1.5), Vec2::splat(7.0 * k)), 0, s, egui::StrokeKind::Middle);
            p.line_segment([c + v(-1.5, -4.5), c + v(4.5, -4.5)], s);
            p.line_segment([c + v(4.5, -4.5), c + v(4.5, 1.5)], s);
        }
        ChromeIcon::Close => {
            p.line_segment([c + v(-4.0, -4.0), c + v(4.0, 4.0)], s);
            p.line_segment([c + v(-4.0, 4.0), c + v(4.0, -4.0)], s);
        }
    }
}

fn edge_resize(ctx: &egui::Context) {
    use egui::{CursorIcon as C, ResizeDirection as D};
    if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
        return;
    }
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let r = ctx.content_rect();
    let m = 5.0;
    let (l, rt, t, b) = (pos.x < r.left() + m, pos.x > r.right() - m, pos.y < r.top() + m, pos.y > r.bottom() - m);
    let (dir, cursor) = match (l, rt, t, b) {
        (true, _, true, _) => (D::NorthWest, C::ResizeNorthWest),
        (_, true, true, _) => (D::NorthEast, C::ResizeNorthEast),
        (true, _, _, true) => (D::SouthWest, C::ResizeSouthWest),
        (_, true, _, true) => (D::SouthEast, C::ResizeSouthEast),
        (true, _, _, _) => (D::West, C::ResizeWest),
        (_, true, _, _) => (D::East, C::ResizeEast),
        (_, _, true, _) => (D::North, C::ResizeNorth),
        (_, _, _, true) => (D::South, C::ResizeSouth),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

fn encode_png(img: &egui::ColorImage) -> Option<Vec<u8>> {
    let [w, h] = img.resolution();
    let rgba: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
    let buf = image::RgbaImage::from_raw(w as u32, h as u32, rgba)?;
    let mut out = std::io::Cursor::new(Vec::new());
    buf.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.transcript_rects.clear();
        if let Some(h) = self.restore.take() {
            self.restore_handoff(h, &ctx);
            if std::mem::take(&mut self.start_minimized) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        if let Some((path, frames)) = self.claimed.as_mut() {
            // A few frames in, the new window is on screen: let the old instance close.
            *frames += 1;
            if *frames >= 3 {
                update::finish(path);
                self.claimed = None;
            } else {
                ctx.request_repaint();
            }
        }
        if self.startup_ui(&ctx) {
            // Keep the choice modal in charge of the keyboard until it is answered.
            ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_))));
        }
        if let Some(prompt) = self.autostart.take_if(|_| !self.tabs.is_empty()) {
            self.apply(0, PaneAction::Start { resume: false }, &ctx);
            let tab = &mut self.tabs[self.active];
            if let Some(s) = tab.panes[0].session.as_mut() {
                s.send(prompt, Vec::new());
            }
        }
        let minimized = ctx.input(|i| i.viewport().minimized == Some(true));
        let window_focused = ctx.input(|i| i.viewport().focused != Some(false));
        self.poll_sessions(&ctx, minimized, window_focused);
        self.drive_update(&ctx);
        if minimized {
            if self.dirty {
                self.save();
            }
            return;
        }
        edge_resize(&ctx);
        // Before hotkeys and panes, so an open lightbox swallows esc instead of interrupting Claude.
        view::lightbox_keys(&ctx, &mut self.lightbox);
        self.handle_hotkeys(&ctx);
        if self.file_view.is_some() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.file_view = None;
        }

        egui::Panel::top("tabs")
            .frame(Frame::new().fill(Color32::from_gray(0x1c)).inner_margin(Margin { left: 4, right: 0, top: 0, bottom: 0 }))
            .show(ui, |ui| self.tab_bar(ui));

        let rects = egui::CentralPanel::no_frame()
            .show(ui, |ui| {
                ui.painter().rect_filled(ui.max_rect(), 0, BG);
                let inner = ui.max_rect().shrink(GAP);
                let mut child = ui.new_child(UiBuilder::new().max_rect(inner));
                self.grid(&mut child)
            })
            .inner;
        self.handle_drops(&ctx, &rects);
        view::lightbox_ui(&ctx, &mut self.lightbox);
        if let Some(v) = view::take_open_file(&ctx) {
            self.file_view = Some(v);
        }
        view::file_viewer_ui(&ctx, &mut self.file_view);
        self.settings_window(&ctx);
        ui.painter().rect_stroke(ctx.content_rect(), 0, Stroke::new(1.0, Color32::from_gray(0x33)), egui::StrokeKind::Inside);
        if self.handing_off.is_some() || self.handed_off {
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("updating")));
            let r = ctx.content_rect();
            painter.rect_filled(r, 0, Color32::from_black_alpha(140));
            painter.text(r.center(), Align2::CENTER_CENTER, "Updating Claude Grid…", FontId::proportional(18.0), Color32::WHITE);
        }

        if self.dirty {
            self.save();
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if !raw.events.is_empty() {
            self.last_input = std::time::Instant::now();
        }
        if self.handing_off.is_some() || self.handed_off {
            // Mid-handoff nothing typed here would reach the new window.
            raw.events.clear();
        }
        press_beside_line_selects_from_its_end(ctx, &self.transcript_rects, raw);
        instant_wheel(raw);
    }

    fn on_exit(&mut self) {
        log!("on_exit: window closing, saving state");
        self.save_state(true);
    }
}

fn write_state(json: String, wait: bool) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LATEST: AtomicU64 = AtomicU64::new(0);
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let generation = LATEST.fetch_add(1, Ordering::SeqCst) + 1;
    let write = move || {
        let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        if LATEST.load(Ordering::SeqCst) != generation {
            return;
        }
        let path = config_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, json);
    };
    if wait {
        write();
    } else {
        std::thread::spawn(write);
    }
}

fn press_beside_line_selects_from_its_end(ctx: &egui::Context, transcripts: &[Rect], raw: &mut egui::RawInput) {
    use egui::{Event, PointerButton};
    let Some(press) = raw.events.iter().position(|e| matches!(e, Event::PointerButton { button: PointerButton::Primary, pressed: true, .. })) else {
        return;
    };
    let Event::PointerButton { pos, .. } = raw.events[press] else {
        return;
    };
    let Some(area) = transcripts.iter().find(|r| r.contains(pos)) else {
        return;
    };
    let Some(layer) = ctx.layer_id_at(pos) else {
        return;
    };
    let target = ctx.viewport(|vp| {
        let widgets: Vec<_> = vp.prev_pass.widgets.get_layer(layer).filter(|w| w.enabled && area.intersects(w.interact_rect)).collect();
        if widgets.iter().any(|w| w.sense.senses_click() && w.interact_rect.contains(pos)) {
            return None;
        }
        widgets
            .iter()
            .filter(|w| w.sense.senses_click() && w.sense.senses_drag())
            .map(|w| w.interact_rect)
            .filter(|r| r.right() < pos.x && r.left() >= area.left() && r.y_range().contains(pos.y))
            .max_by(|a, b| a.right().total_cmp(&b.right()))
            .map(|r| pos2(r.right() - 1.0, pos.y))
    });
    let Some(target) = target else {
        return;
    };
    for e in &mut raw.events[..=press] {
        match e {
            Event::PointerMoved(p) | Event::PointerButton { pos: p, .. } => *p = target,
            _ => {}
        }
    }
}

// egui eases any wheel step of 8 points or more over several frames; steps below that apply at once.
fn instant_wheel(raw: &mut egui::RawInput) {
    use egui::{Event, MouseWheelUnit, TouchPhase};
    const STEP: f32 = 7.5;
    const LINES_PER_NOTCH: f32 = 3.0;
    const LINE_HEIGHT: f32 = 20.0;
    let line = LINES_PER_NOTCH * LINE_HEIGHT;
    let page = raw.screen_rect.map_or(800.0, |r| r.height());
    let mut out = Vec::with_capacity(raw.events.len());
    for e in raw.events.drain(..) {
        let Event::MouseWheel { unit, delta, modifiers, phase: TouchPhase::Move, source } = e else {
            out.push(e);
            continue;
        };
        let points = match unit {
            MouseWheelUnit::Point => delta,
            MouseWheelUnit::Line => delta * line,
            MouseWheelUnit::Page => delta * page,
        };
        let n = (points.length() / STEP).ceil().max(1.0);
        for _ in 0..n as usize {
            out.push(Event::MouseWheel { unit: MouseWheelUnit::Point, delta: points / n, modifiers, phase: TouchPhase::Move, source });
        }
    }
    raw.events = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(was: [u8; 6], now: [u8; 6]) -> Vec<usize> {
        queue_order(&was.map(|b| b == 1), &now.map(|b| b == 1))
    }

    #[test]
    fn starting_moves_to_the_front() {
        assert_eq!(order([1, 0, 0, 0, 0, 0], [1, 0, 0, 0, 1, 0]), [4, 0, 1, 2, 3, 5]);
    }

    #[test]
    fn finishing_moves_behind_the_working_ones_only() {
        assert_eq!(order([1, 1, 1, 0, 0, 0], [0, 1, 1, 0, 0, 0]), [1, 2, 0, 3, 4, 5]);
        assert_eq!(order([1, 0, 0, 0, 0, 0], [0; 6]), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn starting_and_finishing_together() {
        assert_eq!(order([1, 1, 0, 0, 0, 0], [0, 1, 0, 0, 0, 1]), [5, 1, 0, 2, 3, 4]);
    }

    #[test]
    fn page_follows_the_focused_pane() {
        let mut tab = Tab::new(new_tab_config(std::path::Path::new("C:/x"), 0));
        tab.add_page();
        assert_eq!((tab.page(), tab.pages(), tab.focused), (1, 2, 4));
        let slot = tab.panes[5].slot;
        tab.focused = 5;
        tab.panes.rotate_right(3);
        tab.hold_slots(slot, None);
        assert_eq!((tab.page(), tab.panes[tab.focused].slot), (0, slot));
        tab.remove_page();
        assert_eq!((tab.pages(), tab.can_remove_page()), (1, false));
        assert!(tab.focused < PAGE);
    }

    /// Draws one frame of the tab bar and returns where `find` was written, if it was.
    fn bar_frame(app: &mut App, ctx: &egui::Context, time: &mut f64, events: Vec<egui::Event>, find: &str) -> Option<egui::Pos2> {
        *time += 0.3;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 1000.0))),
            time: Some(*time),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            egui::Panel::top("tabs").show(ui, |ui| app.tab_bar(ui));
        });
        out.textures_delta.clear();
        out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == find => Some(t.pos + t.galley.size() / 2.0),
            _ => None,
        })
    }

    #[test]
    fn tab_menu_adds_and_removes_pages() {
        // SAFETY: no other test reads or writes these.
        unsafe {
            std::env::set_var("CLAUDE_GRID_CONFIG", std::env::temp_dir().join("claude-grid-no-such-dir").join("state.json"));
            std::env::set_var("CLAUDE_GRID_NO_UPDATE", "1");
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, None);
        for i in 0..2 {
            app.tabs.push(Tab::new(new_tab_config(std::path::Path::new("C:/x"), i)));
        }
        let mut time = 0.0;
        let mut click = |app: &mut App, pos: egui::Pos2, button, find: &str| {
            time += 1.0;
            let press = |pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
            bar_frame(app, &ctx, &mut time, vec![egui::Event::PointerMoved(pos)], "");
            bar_frame(app, &ctx, &mut time, vec![press(true)], "");
            bar_frame(app, &ctx, &mut time, vec![press(false)], "");
            bar_frame(app, &ctx, &mut time, vec![], find)
        };
        use egui::PointerButton::{Primary, Secondary};
        click(&mut app, pos2(5.0, 500.0), Primary, "");
        let at = app.tab_rects[1].left_center() + vec2(30.0, 0.0);
        let add = click(&mut app, at, Secondary, "Add page").expect("the menu offers Add page");
        click(&mut app, add, Primary, "");
        assert_eq!((app.active, app.tabs[1].pages(), app.tabs[1].page()), (1, 2, 1));

        let first = app.tab_rects[1].right_center() - vec2(6.0 + 4.0 + PAGE_CHIP_W * 1.5, 0.0);
        click(&mut app, first, Primary, "");
        assert_eq!((app.tabs[1].page(), app.settings.is_none()), (0, true));

        let remove = click(&mut app, at, Secondary, "Remove page").expect("the menu offers Remove page");
        click(&mut app, remove, Primary, "");
        assert_eq!((app.tabs[0].pages(), app.tabs[1].pages()), (1, 1));
    }
}
