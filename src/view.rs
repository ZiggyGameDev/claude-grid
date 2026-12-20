use crate::session::{Entry, Img, Session, Status, SubStep, ToolResult};
use egui::{Color32, CornerRadius, Frame, Margin, RichText, Sense, Ui, Vec2};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use serde_json::Value;
use std::path::Path;

pub const ACCENT: Color32 = Color32::from_rgb(0xD9, 0x77, 0x57);
pub const DIM: Color32 = Color32::from_gray(0x8a);
pub const GREEN: Color32 = Color32::from_rgb(0x4e, 0xba, 0x65);
pub const BASH: Color32 = Color32::from_rgb(0xfd, 0x5d, 0xb1);
pub const RED: Color32 = Color32::from_rgb(0xe0, 0x5a, 0x5a);
const USER_BG: Color32 = Color32::from_gray(0x2a);
const THUMB: Vec2 = Vec2::new(432.0, 312.0);

/// The zoomed-in media view: every image/video in the pane it was opened from, with one shown.
pub struct Lightbox {
    items: Vec<Img>,
    index: usize,
    /// Set until the pane's transcript has filled `items` with the rest of its media.
    gathered: bool,
    /// Scroll the carousel to the current item on the next frame.
    scroll: bool,
    /// Plays the current item when it's a video.
    player: Option<crate::video::VideoPlayer>,
}

impl Lightbox {
    fn new(img: Img) -> Self {
        Self { items: vec![img], index: 0, gathered: false, scroll: true, player: None }
    }

    /// Fills in every openable item from the session, keeping the opened one selected.
    fn gather(&mut self, session: &Session) {
        self.gathered = true;
        let current = self.items[self.index].clone();
        let mut items: Vec<Img> = Vec::new();
        for img in session.entries.iter().flat_map(entry_images) {
            if !items.iter().any(|i| i.uri == img.uri) {
                items.push(img.clone());
            }
        }
        if let Some(k) = items.iter().position(|i| i.uri == current.uri) {
            self.items = items;
            self.index = k;
        }
    }

    fn go(&mut self, delta: isize) {
        let n = self.items.len() as isize;
        let k = (self.index as isize + delta).clamp(0, n - 1) as usize;
        if k != self.index {
            self.index = k;
            self.scroll = true;
        }
    }
}

pub struct Jump {
    pub entry: usize,
    pub at: std::time::Instant,
    pub scrolled: bool,
}

const JUMP_FLASH_SECS: f32 = 1.6;

#[derive(Default)]
pub struct HeightCache {
    width: f32,
    verbose: bool,
    rows: Vec<Option<(u64, f32)>>,
    layout: Vec<Row>,
    layout_len: usize,
    layout_rev: u64,
    textured: std::collections::HashSet<usize>,
}

const OFFSCREEN_MARGIN: f32 = 400.0;
const TEXTURE_KEEP_MARGIN: f32 = 4000.0;

fn entry_images(entry: &Entry) -> Vec<&Img> {
    match entry {
        Entry::User { images, .. } => images.iter().collect(),
        Entry::Text { files, .. } => files.iter().map(|(_, img)| img).collect(),
        Entry::Tool { result: Some(r), .. } => r.images.iter().collect(),
        _ => Vec::new(),
    }
}

fn entry_signature(entry: &Entry) -> u64 {
    match entry {
        Entry::User { text, images } => text.len() as u64 ^ ((images.len() as u64) << 40),
        Entry::Text { text, files } => text.len() as u64 ^ ((files.len() as u64) << 40),
        Entry::Thinking(t) => t.len() as u64,
        Entry::Tool { result, children, .. } => {
            1 + result.as_ref().map_or(0, |r| 2 + r.text.len() as u64 + ((r.images.len() as u64) << 40)) + ((children.len() as u64) << 48)
        }
        Entry::Bash { output, .. } => output.len() as u64,
        Entry::Info(t) | Entry::Error(t) => t.len() as u64,
        Entry::Done { .. } => 0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lookup {
    Read,
    Search,
    List,
    Other,
    Web,
    Misc,
}

const EDIT_TOOLS: [&str; 4] = ["Edit", "MultiEdit", "Write", "NotebookEdit"];
const SUMMARY_TOOLS: [&str; 5] = ["Read", "NotebookRead", "Grep", "Glob", "LS"];
/// Diff or file lines shown before "… +N lines"; the terminal UI shows about this many.
const DIFF_PREVIEW_LINES: usize = 40;
const WRITE_PREVIEW_LINES: usize = 10;

const STANDALONE_TOOLS: [&str; 8] = ["Agent", "Task", "AskUserQuestion", "ExitPlanMode", "EnterPlanMode", "TodoWrite", "SendUserFile", "PushNotification"];

const READ_CMDS: [&str; 9] = ["cat", "head", "tail", "type", "get-content", "gc", "less", "more", "bat"];
const SEARCH_CMDS: [&str; 8] = ["grep", "rg", "egrep", "find", "fd", "select-string", "sls", "findstr"];
const LIST_CMDS: [&str; 6] = ["ls", "dir", "tree", "get-childitem", "gci", "ll"];
const QUIET_CMDS: [&str; 22] = [
    "wc", "pwd", "which", "where", "file", "stat", "du", "sort", "uniq", "cut", "tr", "echo", "test-path", "get-item", "resolve-path",
    "split-path", "get-location", "measure-object", "select-object", "format-table", "where-object", "out-string",
];
const GIT_READ: [&str; 8] = ["status", "log", "diff", "show", "branch", "blame", "rev-parse", "ls-files"];

fn shell_lookup(command: &str) -> Option<Lookup> {
    let mut kind: Option<Lookup> = None;
    if command.contains('`') || command.contains("$(") {
        return None;
    }
    let mut rest = command.replace("2>/dev/null", "").replace("2>$null", "").replace("2>&1", "");
    if rest.contains('>') {
        return None;
    }
    for sep in ["&&", "||", ";", "\n"] {
        rest = rest.replace(sep, "|");
    }
    for segment in rest.split('|').map(str::trim).filter(|s| !s.is_empty()) {
        let mut words = segment.split_whitespace();
        let first = words.next().unwrap_or_default().to_ascii_lowercase();
        let first = first.rsplit(['/', '\\']).next().unwrap_or_default().trim_end_matches(".exe").to_string();
        let this = match first.as_str() {
            "cd" | "set-location" => continue,
            "sed" if segment.contains(" -n") && !segment.contains(" -i") => Lookup::Read,
            "git" => match words.find(|w| !w.starts_with('-')) {
                Some(sub) if GIT_READ.contains(&sub) => Lookup::Other,
                _ => return None,
            },
            c if READ_CMDS.contains(&c) => Lookup::Read,
            c if SEARCH_CMDS.contains(&c) => Lookup::Search,
            c if LIST_CMDS.contains(&c) => Lookup::List,
            c if QUIET_CMDS.contains(&c) => Lookup::Other,
            _ => return None,
        };
        if kind.is_none_or(|k| k == Lookup::Other) {
            kind = Some(this);
        }
    }
    kind
}

fn lookup_kind(entry: &Entry) -> Option<Lookup> {
    let Entry::Tool { name, input, result, .. } = entry else { return None };
    // A failed call stays visible on its own, error and all, as in the terminal UI.
    if result.as_ref().is_some_and(|r| r.is_error) {
        return None;
    }
    match name.as_str() {
        "Read" | "NotebookRead" => Some(Lookup::Read),
        "Grep" | "Glob" => Some(Lookup::Search),
        "LS" => Some(Lookup::List),
        "Bash" | "PowerShell" if input.get("run_in_background").and_then(Value::as_bool) != Some(true) => {
            // Only read-only commands fold into a group; builds, tests and the like show their output.
            shell_lookup(input.get("command").and_then(Value::as_str).unwrap_or_default())
        }
        "Bash" | "PowerShell" => None,
        // Edits always stand alone so their diffs are never folded away.
        n if EDIT_TOOLS.contains(&n) => None,
        "WebSearch" | "WebFetch" => Some(Lookup::Web),
        n if STANDALONE_TOOLS.contains(&n) || n.to_lowercase().contains("artifact") => None,
        _ => Some(Lookup::Misc),
    }
}

#[derive(Clone, Copy)]
struct Row {
    start: usize,
    end: usize,
    group: bool,
}

fn transcript_rows(entries: &[Entry], verbose: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        let mut end = i;
        let mut lookups = 0;
        while !verbose && end < entries.len() {
            match &entries[end] {
                e if lookup_kind(e).is_some() => lookups += 1,
                Entry::Thinking(_) if lookups > 0 => {}
                _ => break,
            }
            end += 1;
        }
        while end > i && matches!(entries[end - 1], Entry::Thinking(_)) {
            end -= 1;
        }
        if lookups >= 2 {
            rows.push(Row { start: i, end, group: true });
            i = end;
        } else {
            rows.push(Row { start: i, end: i + 1, group: false });
            i += 1;
        }
    }
    rows
}

fn group_summary(entries: &[Entry], running: bool) -> String {
    let mut counts = [0usize; 6];
    for e in entries {
        if let Some(k) = lookup_kind(e) {
            counts[k as usize] += 1;
        }
    }
    let verbs: [(&str, &str, &str, &str); 6] = [
        ("Read", "Reading", "file", "files"),
        ("Searched for", "Searching for", "pattern", "patterns"),
        ("Listed", "Listing", "directory", "directories"),
        ("Ran", "Running", "command", "commands"),
        ("Made", "Making", "web request", "web requests"),
        ("Used", "Using", "other tool", "other tools"),
    ];
    let parts: Vec<String> = verbs
        .iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .enumerate()
        .map(|(k, ((past, now, one, many), n))| {
            let verb = if running { now } else { past };
            let verb = if k == 0 { verb.to_string() } else { verb.to_lowercase() };
            format!("{verb} {}", plural(n, one, many))
        })
        .collect();
    let mut text = parts.join(", ");
    if running {
        text.push('…');
    }
    text
}

pub fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

fn group_ui(ui: &mut Ui, start: usize, members: &[Entry], md: &mut CommonMarkCache, lightbox: &mut Option<Lightbox>, session: &Session) {
    let open_id = ui.make_persistent_id(("lookup_group", start));
    let open = ui.data(|d| d.get_temp::<bool>(open_id).unwrap_or(false));
    let running = session.status == Status::Busy && members.iter().any(|e| matches!(e, Entry::Tool { result: None, .. }));
    let failed = members.iter().any(|e| matches!(e, Entry::Tool { result: Some(r), .. } if r.is_error));
    let color = if running {
        ACCENT
    } else if failed {
        RED
    } else {
        GREEN
    };
    let arrow = if open { "▾" } else { "▸" };
    let cli_summary = members.iter().rev().find_map(|e| match e {
        Entry::Tool { id, .. } => session.tool_summaries.get(id),
        _ => None,
    });
    let mut label = match cli_summary.filter(|_| !running) {
        Some(s) => format!("{s}  ({}) {arrow}", group_summary(members, false)),
        None => format!("{} {arrow}", group_summary(members, running)),
    };
    if running {
        let current = members.iter().rev().find_map(|e| match e {
            Entry::Tool { name, input, result: None, .. } => Some(tool_summary(name, input)),
            _ => None,
        });
        if let Some(c) = current {
            label.push_str(&format!("  {c}"));
        }
    }
    bullet_row(ui, color, |ui| {
        let r = ui.add(egui::Label::new(RichText::new(label).monospace().color(Color32::from_gray(0xcc))).truncate().sense(Sense::click()));
        if r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Show each call (ctrl+o shows everything)").clicked() {
            ui.data_mut(|d| d.insert_temp(open_id, !open));
        }
    });
    if !open {
        let images: Vec<Img> = members
            .iter()
            .filter_map(|e| match e {
                Entry::Tool { result: Some(r), .. } => Some(r.images.iter().cloned()),
                _ => None,
            })
            .flatten()
            .collect();
        if !images.is_empty() {
            thumbs(ui, &images, lightbox);
        }
        return;
    }
    for (k, entry) in members.iter().enumerate() {
        ui.push_id(start + k, |ui| entry_ui(ui, entry, md, lightbox, false, session));
    }
}

pub fn transcript(
    ui: &mut Ui,
    session: &Session,
    md: &mut CommonMarkCache,
    lightbox: &mut Option<Lightbox>,
    verbose: bool,
    jump: &mut Option<Jump>,
    heights: &mut HeightCache,
) -> Option<usize> {
    ui.spacing_mut().item_spacing.y = 8.0;
    let viewport_top = ui.clip_rect().top();
    let mut prompt_above: Option<(usize, f32)> = None;
    let width = ui.available_width();
    if heights.width != width || heights.verbose != verbose {
        let textured = std::mem::take(&mut heights.textured);
        *heights = HeightCache { width, verbose, textured, ..Default::default() };
    }
    // A result can move a call out of a group (a failure) without adding entries.
    if heights.layout_len != session.entries.len() || heights.layout_rev != session.rev || heights.layout.is_empty() {
        heights.layout = transcript_rows(&session.entries, verbose);
        heights.layout_len = session.entries.len();
        heights.layout_rev = session.rev;
    }
    heights.rows.resize(session.entries.len(), None);
    let visible = ui.clip_rect().expand2(egui::vec2(0.0, OFFSCREEN_MARGIN));
    for k in 0..heights.layout.len() {
        let row = heights.layout[k];
        let members = &session.entries[row.start..row.end];
        let mut sig = members.iter().fold(row.end as u64, |acc, e| acc.rotate_left(7) ^ entry_signature(e));
        if row.group {
            let open = ui.data(|d| d.get_temp::<bool>(ui.make_persistent_id(("lookup_group", row.start))).unwrap_or(false));
            sig ^= 0x9e37_79b9 * (1 + open as u64);
        }
        let cached = heights.rows[row.start].filter(|(s, _)| *s == sig).map(|(_, h)| h);
        let jumping = jump.as_ref().is_some_and(|j| (row.start..row.end).contains(&j.entry));
        let top = ui.cursor().top();
        let rect = match cached {
            Some(h) if !jumping && (top > visible.bottom() || top + h < visible.top()) => {
                let far = top > visible.bottom() + TEXTURE_KEEP_MARGIN || top + h < visible.top() - TEXTURE_KEEP_MARGIN;
                if far && heights.textured.remove(&row.start) {
                    for img in members.iter().flat_map(entry_images) {
                        ui.ctx().forget_image(&img.uri);
                    }
                }
                ui.allocate_space(egui::vec2(width, h)).1
            }
            _ => {
                if members.iter().any(|e| !entry_images(e).is_empty()) {
                    heights.textured.insert(row.start);
                }
                let rect = if row.group {
                    ui.scope(|ui| group_ui(ui, row.start, members, md, lightbox, session)).response.rect
                } else if let Entry::User { text, images } = &members[0] {
                    ui.push_id(row.start, |ui| user_ui(ui, text, images, lightbox, session, Some(row.start))).response.rect
                } else {
                    ui.push_id(row.start, |ui| entry_ui(ui, &members[0], md, lightbox, verbose, session)).response.rect
                };
                heights.rows[row.start] = Some((sig, rect.height()));
                rect
            }
        };
        if matches!(members[0], Entry::User { .. }) && rect.top() < viewport_top {
            prompt_above = Some((row.start, rect.bottom()));
        }
        let Some(j) = jump.as_mut().filter(|j| (row.start..row.end).contains(&j.entry)) else {
            continue;
        };
        if !j.scrolled {
            ui.scroll_to_rect(rect, Some(egui::Align::TOP));
            j.scrolled = true;
        }
        let fade = 1.0 - j.at.elapsed().as_secs_f32() / JUMP_FLASH_SECS;
        if fade > 0.0 {
            ui.painter().rect_stroke(rect.expand(3.0), 4, egui::Stroke::new(2.0, ACCENT.gamma_multiply(fade)), egui::StrokeKind::Outside);
            ui.ctx().request_repaint();
        }
    }
    if ui.cursor().top() < visible.top() {
        ui.ctx().request_repaint();
    }
    if jump.as_ref().is_some_and(|j| j.entry >= session.entries.len() || j.at.elapsed().as_secs_f32() > JUMP_FLASH_SECS) {
        *jump = None;
    }
    if !session.live_text.is_empty() {
        bullet_row(ui, Color32::WHITE, |ui| {
            CommonMarkViewer::new().show(ui, md, &session.live_text);
        });
    }
    if let Some(retry) = &session.retry {
        ui.label(RichText::new(retry).color(ACCENT).small());
    }
    // A thumbnail in this pane was just clicked: give the lightbox the pane's other media too.
    if let Some(lb) = lightbox.as_mut().filter(|lb| !lb.gathered) {
        lb.gather(session);
    }
    prompt_above.filter(|&(_, bottom)| bottom < viewport_top).map(|(i, _)| i)
}

pub fn sticky_prompt(ui: &mut Ui, area: egui::Rect, session: &Session, entry: usize) -> bool {
    let Some(Entry::User { text, images }) = session.entries.get(entry) else { return false };
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let label = match (first.is_empty(), images.len()) {
        (true, 0) => return false,
        (true, n) => format!("❯ [{n} image{}]", if n == 1 { "" } else { "s" }),
        _ => format!("❯ {first}"),
    };
    let rect = egui::Rect::from_min_size(area.min, egui::vec2(area.width() - 10.0, 24.0));
    let resp = ui.interact(rect, ui.scope_id().with("sticky_prompt"), Sense::click());
    let fill = if resp.hovered() { Color32::from_gray(0x33) } else { USER_BG };
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius { nw: 0, ne: 0, sw: 4, se: 4 }, fill);
    let galley = painter.layout_no_wrap(label, egui::FontId::monospace(13.0), Color32::from_gray(0xe8));
    let text_rect = rect.shrink2(egui::vec2(8.0, 0.0));
    painter.with_clip_rect(text_rect).galley(egui::pos2(text_rect.left(), rect.center().y - galley.size().y / 2.0), galley, Color32::from_gray(0xe8));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Jump to this prompt").clicked()
}

const PICKED_UP_FLASH_SECS: f32 = 4.0;

/// A prompt bubble. One Claude hasn't read yet (queued behind the running turn) is drawn dimmed
/// with a dashed-looking accent outline and a badge, and right-clicking it offers to send it now;
/// once Claude picks it up the badge briefly turns into a green "picked up".
fn user_ui(ui: &mut Ui, text: &str, images: &[Img], lightbox: &mut Option<Lightbox>, session: &Session, index: Option<usize>) {
    let queued = index.is_some_and(|i| session.is_queued_entry(i));
    let picked = index.and_then(|i| session.picked_up_entry(i)).map(|d| d.as_secs_f32()).filter(|s| *s < PICKED_UP_FLASH_SECS);
    let text_color = if queued { Color32::from_gray(0x9a) } else { Color32::from_gray(0xe8) };
    let out = Frame::new()
        .fill(if queued { Color32::from_gray(0x22) } else { USER_BG })
        .stroke(if queued { egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.8)) } else { egui::Stroke::NONE })
        .inner_margin(Margin::symmetric(8, 6))
        .corner_radius(CornerRadius::same(4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Registered before the content so thumbnails and text keep their own clicks.
            let bg = queued.then(|| ui.interact(ui.max_rect().expand(6.0), ui.scope_id().with("queued_bg"), Sense::click()));
            glyph_row(ui, if queued { "⏳" } else { "❯" }, |ui| {
                if !images.is_empty() {
                    thumbs(ui, images, lightbox);
                }
                if !text.is_empty() {
                    let adj = cell_adjust(ui);
                    ui.add(egui::Label::new(RichText::new(text).color(text_color).extra_letter_spacing(adj).line_height(Some(19.0))).wrap());
                }
            });
            bg
        });
    let rect = out.response.rect;
    let badge = |label: &str, color: Color32| {
        let font = egui::FontId::monospace(11.0);
        let galley = ui.painter().layout_no_wrap(label.to_string(), font, Color32::BLACK);
        let size = galley.size() + egui::vec2(10.0, 4.0);
        let r = egui::Rect::from_min_size(egui::pos2(rect.right() - size.x - 6.0, rect.top() - size.y / 2.0), size);
        ui.painter().rect_filled(r, 3, color);
        ui.painter().galley(r.min + egui::vec2(5.0, 2.0), galley, Color32::BLACK);
    };
    if queued {
        badge("QUEUED · not seen yet", ACCENT);
        let menu = |ui: &mut Ui| {
            if ui.button("⚡ Send now (interrupts Claude)").clicked() {
                session.send_now.set(true);
                ui.close();
            }
        };
        if let Some(bg) = out.inner {
            bg.on_hover_text("Claude hasn't read this yet; it runs after the current step.\nRight-click (or esc) to send it now.").context_menu(menu);
        }
    } else if let Some(age) = picked {
        badge("✓ picked up", GREEN.gamma_multiply(1.0 - (age / PICKED_UP_FLASH_SECS).powi(3)));
        ui.ctx().request_repaint();
    }
}

fn entry_ui(ui: &mut Ui, entry: &Entry, md: &mut CommonMarkCache, lightbox: &mut Option<Lightbox>, verbose: bool, session: &Session) {
    let cwd = session.cwd.as_path();
    match entry {
        Entry::User { text, images } => user_ui(ui, text, images, lightbox, session, None),
        Entry::Text { text, files } => {
            bullet_row(ui, Color32::WHITE, |ui| {
                for (k, seg) in split_tables(text).into_iter().enumerate() {
                    ui.push_id(k, |ui| match seg {
                        Segment::Md(m) => {
                            CommonMarkViewer::new().show(ui, md, &linkify(&m, cwd));
                        }
                        Segment::Table(rows) => table_ui(ui, &rows),
                    });
                }
                if !files.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for (path, img) in files {
                            file_thumb(ui, path, img, lightbox);
                        }
                    });
                }
            });
        }
        Entry::Thinking(t) => {
            egui::CollapsingHeader::new(RichText::new("✻ Thinking").italics().color(DIM))
                .open(if verbose { Some(true) } else { None })
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(RichText::new(t).italics().color(DIM));
                });
        }
        Entry::Tool { id, name, input, result, children } => {
            tool_ui(ui, id, name, input, result.as_ref(), children, md, lightbox, verbose, session)
        }
        Entry::Bash { command, output } => {
            gutter_row(
                ui,
                |ui| {
                    let open_id = ui.make_persistent_id("bang");
                    let open = verbose || ui.data(|d| d.get_temp::<bool>(open_id).unwrap_or(false));
                    let arrow = if output.is_empty() { "" } else if open { " ▾" } else { " ▸" };
                    let first = command.lines().next().unwrap_or_default();
                    let r = ui.add(egui::Label::new(RichText::new(format!("! {first}{arrow}")).monospace().color(BASH)).truncate().sense(Sense::click()));
                    if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        ui.data_mut(|d| d.insert_temp(open_id, !open));
                    }
                    if open && !output.is_empty() {
                        ui.add(egui::Label::new(RichText::new(clip(output, 20_000)).monospace().small().color(DIM)).wrap());
                    }
                },
                |_, _| {},
            );
        }
        Entry::Info(t) => {
            ui.label(RichText::new(t).italics().color(DIM).small());
        }
        Entry::Error(t) => {
            ui.label(RichText::new(t).color(RED).monospace().small());
        }
        Entry::Done { duration_ms, turns, at } => {
            let secs = *duration_ms as f64 / 1000.0;
            let time = if secs >= 60.0 {
                format!("{}m {:.0}s", (secs / 60.0) as u64, secs % 60.0)
            } else {
                format!("{secs:.1}s")
            };
            // Only drawn while its pane is on screen, so the "ago" text only ticks for the open tab.
            let elapsed = at.elapsed().unwrap_or_default().as_secs();
            let mins = elapsed / 60;
            let since = match mins {
                0 => "just now".to_string(),
                1..=59 => format!("{mins}m ago"),
                _ => format!("{}h {}m ago", mins / 60, mins % 60),
            };
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(60 - elapsed % 60));
            let text = format!(
                "✻ Done in {time} · {} · finished {} ({since})",
                plural(*turns as usize, "turn", "turns"),
                crate::log::clock(*at)
            );
            ui.label(RichText::new(text).color(DIM).small());
        }
    }
}

fn bullet_row(ui: &mut Ui, color: Color32, add: impl FnOnce(&mut Ui)) {
    gutter_row(ui, add, |p, top| {
        p.circle_filled(top + egui::vec2(6.0, 10.0), 3.5, color);
    });
}

fn glyph_row(ui: &mut Ui, glyph: &str, add: impl FnOnce(&mut Ui)) {
    let glyph = glyph.to_string();
    gutter_row(ui, add, move |p, top| {
        p.text(top + egui::vec2(2.0, 1.0), egui::Align2::LEFT_TOP, glyph, egui::FontId::monospace(13.0), DIM);
    });
}

fn gutter_row(ui: &mut Ui, add: impl FnOnce(&mut Ui), paint: impl FnOnce(&egui::Painter, egui::Pos2)) {
    let top = ui.cursor().min;
    Frame::new()
        .inner_margin(Margin { left: 18, right: 6, top: 0, bottom: 0 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            add(ui);
        });
    paint(ui.painter(), top);
}

pub fn tool_summary(name: &str, input: &Value) -> String {
    let key = match name {
        "Bash" | "PowerShell" => "command",
        "Read" | "Write" | "Edit" | "NotebookEdit" => "file_path",
        "Grep" | "Glob" => "pattern",
        "WebFetch" => "url",
        "WebSearch" => "query",
        "Task" | "Agent" => "description",
        "Skill" => "skill",
        _ => "",
    };
    if name == "AskUserQuestion" {
        return input.pointer("/questions/0/question").and_then(Value::as_str).unwrap_or_default().to_string();
    }
    let value = input
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| input.as_object()?.values().find_map(|v| v.as_str().map(str::to_string)))
        .unwrap_or_default();
    let first = value.lines().next().unwrap_or_default();
    let mut s: String = first.chars().take(120).collect();
    if s.len() < value.len() {
        s.push('…');
    }
    s
}

fn tool_ui(
    ui: &mut Ui,
    id: &str,
    name: &str,
    input: &Value,
    result: Option<&ToolResult>,
    children: &[SubStep],
    md: &mut CommonMarkCache,
    lightbox: &mut Option<Lightbox>,
    verbose: bool,
    session: &Session,
) {
    let started = session.tool_started.get(id).filter(|_| result.is_none() && session.status == Status::Busy);
    let waiting = started.is_some() && session.pending.iter().any(|p| p.tool_use_id.as_deref() == Some(id));
    let color = match result {
        None => ACCENT,
        Some(r) if r.is_error => RED,
        Some(_) => GREEN,
    };
    let open_id = ui.make_persistent_id(("tool", id));
    let open = verbose || ui.data(|d| d.get_temp::<bool>(open_id).unwrap_or(false));
    if name == "TodoWrite" {
        return todo_ui(ui, input, color);
    }
    let shell = matches!(name, "Bash" | "PowerShell");
    let arrow = if open { "▾" } else { "▸" };
    let mut header = egui::text::LayoutJob::default();
    let size = ui.style().text_styles[&egui::TextStyle::Monospace].size;
    let adj = cell_adjust(ui);
    let fmt = |font: egui::FontId, color: Color32| egui::TextFormat { extra_letter_spacing: adj, ..egui::TextFormat::simple(font, color) };
    header.append(name, 0.0, fmt(egui::FontId::new(size, egui::FontFamily::Name("bold".into())), Color32::WHITE));
    header.append(&format!("({}) {arrow}", tool_summary(name, input)), 0.0, fmt(egui::FontId::monospace(size), Color32::from_gray(0xcc)));
    let small = egui::FontId::monospace(size * 0.85);
    let mut extras: Vec<String> = Vec::new();
    if input.get("run_in_background").and_then(Value::as_bool) == Some(true) {
        extras.push("in background".into());
    }
    if let Some(ms) = input.get("timeout").and_then(Value::as_u64) {
        extras.push(format!("timeout {}", fmt_secs(ms / 1000)));
    }
    if let Some(t) = started {
        let state = if waiting { "waiting for permission" } else { "running" };
        let mut line = format!("  {state} {}", fmt_secs(t.elapsed().as_secs()));
        for e in &extras {
            line.push_str(" · ");
            line.push_str(e);
        }
        if !children.is_empty() {
            line.push_str(&format!(" · {} tool uses", children.len()));
        }
        if let Some((tool, secs)) = session.subagent_progress.get(id) {
            line.push_str(&format!(" · now {tool} {}", fmt_secs(*secs)));
        }
        header.append(&line, 0.0, egui::TextFormat::simple(small, ACCENT));
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
    } else if let Some(d) = session.tool_took.get(id).filter(|d| d.as_secs_f32() >= 1.0) {
        let mut line = format!("  {}", fmt_secs(d.as_secs()));
        if !children.is_empty() {
            line.push_str(&format!(" · {} tool uses", children.len()));
        }
        header.append(&line, 0.0, egui::TextFormat::simple(small, DIM));
    }
    bullet_row(ui, color, |ui| {
        let file = input.get("file_path").or_else(|| input.get("notebook_path")).and_then(Value::as_str);
        let r = ui.add(egui::Label::new(header).truncate().sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
        let r = match file {
            Some(_) => r.on_hover_text("Click to expand · ctrl+click to view the file"),
            None => r,
        };
        if r.clicked() {
            match file.filter(|_| ui.input(|i| i.modifiers.ctrl)) {
                Some(path) => {
                    let line = input.get("offset").and_then(Value::as_u64).unwrap_or(1);
                    request_open_file(ui.ctx(), &format!("file:///{}#L{line}", path.replace('\\', "/")));
                }
                None => {
                    ui.data_mut(|d| d.insert_temp(open_id, !open));
                }
            }
        }
        let edit = EDIT_TOOLS.contains(&name);
        if edit {
            edit_ui(ui, id, name, input, result, open, md);
        } else if open {
            tool_input_ui(ui, name, input, md);
        }
        if !children.is_empty() {
            glyph_row(ui, "⎿", |ui| {
                let shown = if verbose { children.len() } else { 3.min(children.len()) };
                let skipped = children.len() - shown;
                if skipped > 0 {
                    ui.label(RichText::new(format!("+{skipped} more tool uses")).small().color(DIM));
                }
                for c in &children[children.len() - shown..] {
                    ui.add(egui::Label::new(RichText::new(format!("{}({})", c.name, tool_summary(&c.name, &c.input))).monospace().small().color(DIM)).truncate());
                }
                if result.is_none() {
                    ui.label(RichText::new(format!("{} tool uses…", children.len())).small().color(ACCENT));
                }
            });
        }
        let Some(r) = result else { return };
        if !r.images.is_empty() {
            thumbs(ui, &r.images, lightbox);
        }
        if edit || r.text.trim().is_empty() {
            return;
        }
        if SUMMARY_TOOLS.contains(&name) && !r.is_error {
            glyph_row(ui, "⎿", |ui| {
                ui.label(RichText::new(result_summary(name, r)).monospace().small().color(DIM));
                if open {
                    egui::ScrollArea::vertical().id_salt((id, "full")).max_height(400.0).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(clip(&r.text, 60_000)).monospace().small()).wrap());
                    });
                }
            });
            return;
        }
        // Shell output previews like any other result; opening the call shows all of it.
        let full = verbose || (shell && open);
        let lines: Vec<&str> = r.text.lines().collect();
        let preview: String = lines.iter().take(4).copied().collect::<Vec<_>>().join("\n");
        let color = if r.is_error { RED } else { DIM };
        glyph_row(ui, "⎿", |ui| {
            let body = if full { clip(&r.text, 60_000) } else { clip(&preview, 600) };
            ui.add(egui::Label::new(RichText::new(body).monospace().small().color(color)).wrap());
            for url in find_urls(&r.text).into_iter().take(4) {
                ctrl_link(ui, &url, &url);
            }
            if !full && (lines.len() > 4 || r.text.len() > 600) {
                egui::CollapsingHeader::new(RichText::new(format!("… {} lines", lines.len())).small().color(DIM))
                    .id_salt((id, "full"))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(400.0).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(clip(&r.text, 60_000)).monospace().small()).wrap());
                        });
                    });
            }
        });
    });
}

/// "Read 120 lines", "Found 4 files": what the terminal UI shows for lookups instead of their output.
fn result_summary(name: &str, r: &ToolResult) -> String {
    let m = &r.meta;
    let num = |p: &str| m.pointer(p).and_then(Value::as_u64).map(|n| n as usize);
    let lines = r.text.lines().filter(|l| !l.trim().is_empty()).count();
    match name {
        "Read" | "NotebookRead" => match m.get("type").and_then(Value::as_str) {
            Some("image") => "Read image".into(),
            Some("pdf") => "Read PDF".into(),
            Some("notebook") => format!("Read {}", plural(m.pointer("/file/cells").and_then(Value::as_array).map_or(lines, Vec::len), "cell", "cells")),
            _ => format!("Read {}", plural(num("/file/numLines").unwrap_or(lines), "line", "lines")),
        },
        "Grep" => match m.get("mode").and_then(Value::as_str) {
            Some("content") => format!("Found {}", plural(num("/numLines").unwrap_or(lines), "line", "lines")),
            Some("count") => format!("Found {}", plural(num("/numMatches").unwrap_or(lines), "match", "matches")),
            _ => format!("Found {}", plural(num("/numFiles").unwrap_or(lines), "file", "files")),
        },
        "Glob" => {
            let more = if m.get("truncated").and_then(Value::as_bool) == Some(true) { " (truncated)" } else { "" };
            format!("Found {}{more}", plural(num("/numFiles").unwrap_or(lines), "file", "files"))
        }
        _ => format!("Listed {}", plural(lines, "path", "paths")),
    }
}

/// Edit/Write/MultiEdit/NotebookEdit: a real diff from the CLI's hunks, shown without a click,
/// the way the terminal UI does. Falls back to the call's input before the result arrives.
fn edit_ui(ui: &mut Ui, id: &str, name: &str, input: &Value, result: Option<&ToolResult>, open: bool, md: &mut CommonMarkCache) {
    if let Some(r) = result.filter(|r| r.is_error) {
        glyph_row(ui, "⎿", |ui| {
            ui.add(egui::Label::new(RichText::new(clip(&r.text, if open { 60_000 } else { 600 })).monospace().small().color(RED)).wrap());
        });
        if !open {
            return;
        }
    }
    let meta = result.map(|r| &r.meta).unwrap_or(&Value::Null);
    let hunks = meta.get("structuredPatch").and_then(Value::as_array).filter(|h| !h.is_empty());
    if let Some(hunks) = hunks {
        let lines = || hunks.iter().filter_map(|h| h.get("lines").and_then(Value::as_array)).flatten().filter_map(Value::as_str);
        let added = lines().filter(|l| l.starts_with('+')).count();
        let removed = lines().filter(|l| l.starts_with('-')).count();
        let summary = match (added, removed) {
            (a, 0) => format!("Added {}", plural(a, "line", "lines")),
            (0, r) => format!("Removed {}", plural(r, "line", "lines")),
            (a, r) => format!("{} and {}", plural(a, "addition", "additions"), plural(r, "removal", "removals")),
        };
        glyph_row(ui, "⎿", |ui| {
            ui.label(RichText::new(summary).monospace().small().color(DIM));
            diff_ui(ui, hunks, open);
        });
        return;
    }
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or_default();
    match name {
        "Write" => {
            let content = meta.get("content").and_then(Value::as_str).unwrap_or_else(|| s("content"));
            let total = content.lines().count();
            glyph_row(ui, "⎿", |ui| {
                ui.label(RichText::new(format!("Wrote {}", plural(total, "line", "lines"))).monospace().small().color(DIM));
                numbered_ui(ui, content, if open { usize::MAX } else { WRITE_PREVIEW_LINES });
            });
        }
        "Edit" => {
            glyph_row(ui, "⎿", |ui| {
                diff_block(ui, s("old_string"), RED, "-");
                diff_block(ui, s("new_string"), GREEN, "+");
            });
        }
        "MultiEdit" => {
            glyph_row(ui, "⎿", |ui| {
                for (k, e) in input.get("edits").and_then(Value::as_array).into_iter().flatten().enumerate() {
                    ui.push_id((id, k), |ui| {
                        diff_block(ui, e.get("old_string").and_then(Value::as_str).unwrap_or_default(), RED, "-");
                        diff_block(ui, e.get("new_string").and_then(Value::as_str).unwrap_or_default(), GREEN, "+");
                    });
                }
            });
        }
        _ => {
            if open {
                code(ui, s("new_source"), md);
            }
        }
    }
}

/// Unified-diff hunks with old/new line numbers, like the terminal UI's edit view.
fn diff_ui(ui: &mut Ui, hunks: &[Value], open: bool) {
    let max_line = hunks
        .iter()
        .map(|h| {
            let n = |k: &str| h.get(k).and_then(Value::as_u64).unwrap_or(0);
            (n("oldStart") + n("oldLines")).max(n("newStart") + n("newLines"))
        })
        .max()
        .unwrap_or(0);
    let width = max_line.to_string().len();
    let limit = if open { usize::MAX } else { DIFF_PREVIEW_LINES };
    let size = ui.style().text_styles[&egui::TextStyle::Monospace].size * 0.85;
    let font = egui::FontId::monospace(size);
    let mut job = egui::text::LayoutJob::default();
    let mut shown = 0;
    let mut total = 0;
    for (k, h) in hunks.iter().enumerate() {
        let mut old = h.get("oldStart").and_then(Value::as_u64).unwrap_or(1);
        let mut new = h.get("newStart").and_then(Value::as_u64).unwrap_or(1);
        let lines: Vec<&str> = h.get("lines").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
        total += lines.len();
        if k > 0 && shown < limit {
            job.append(&format!("\n{:>width$}  …", ""), 0.0, egui::TextFormat::simple(font.clone(), DIM));
        }
        for line in lines {
            let (sign, body) = line.split_at(line.chars().next().map_or(0, char::len_utf8));
            let (num, color, bg) = match sign {
                "-" => {
                    old += 1;
                    (old - 1, Color32::from_rgb(0xf0, 0xa0, 0xa0), RED.gamma_multiply(0.18))
                }
                "+" => {
                    new += 1;
                    (new - 1, Color32::from_rgb(0xa8, 0xe0, 0xb0), GREEN.gamma_multiply(0.18))
                }
                _ => {
                    old += 1;
                    new += 1;
                    (new - 1, Color32::from_gray(0xb0), Color32::TRANSPARENT)
                }
            };
            if shown >= limit {
                continue;
            }
            let nl = if shown == 0 { "" } else { "\n" };
            shown += 1;
            job.append(&format!("{nl}{num:>width$} "), 0.0, egui::TextFormat::simple(font.clone(), DIM));
            let sign = if sign.is_empty() { " " } else { sign };
            job.append(&format!("{sign} {body}"), 0.0, egui::TextFormat { background: bg, ..egui::TextFormat::simple(font.clone(), color) });
        }
    }
    ui.add(egui::Label::new(job).wrap());
    if total > shown {
        ui.label(RichText::new(format!("… +{} lines (click the call to show all)", total - shown)).small().color(DIM));
    }
}

/// File content with line numbers, cut to `limit` lines.
fn numbered_ui(ui: &mut Ui, content: &str, limit: usize) {
    let total = content.lines().count();
    let width = total.to_string().len();
    let body: String = content.lines().take(limit).enumerate().map(|(k, l)| format!("{:>width$}  {l}\n", k + 1)).collect();
    ui.add(egui::Label::new(RichText::new(body.trim_end()).monospace().small().color(Color32::from_gray(0xb0))).wrap());
    if total > limit {
        ui.label(RichText::new(format!("… +{} lines (click the call to show all)", total - limit)).small().color(DIM));
    }
}

fn todo_ui(ui: &mut Ui, input: &Value, color: Color32) {
    bullet_row(ui, color, |ui| {
        ui.label(RichText::new("Update Todos").strong().monospace());
        let Some(todos) = input.get("todos").and_then(Value::as_array) else { return };
        glyph_row(ui, "⎿", |ui| {
            for t in todos {
                let content = t.get("content").and_then(Value::as_str).unwrap_or_default();
                let (mark, rich) = match t.get("status").and_then(Value::as_str) {
                    Some("completed") => ("☒", RichText::new(content).strikethrough().color(DIM)),
                    Some("in_progress") => ("☐", RichText::new(content).strong().color(Color32::from_rgb(0x8f, 0xb8, 0xff))),
                    _ => ("☐", RichText::new(content)),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(mark).monospace());
                    ui.label(rich.monospace().small());
                });
            }
        });
    });
}

pub fn find_urls(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '`')) {
        if !(token.starts_with("https://") || token.starts_with("http://")) {
            continue;
        }
        let url = token.trim_end_matches(['.', ',', ';', ':', '!', '?']).to_string();
        if !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

pub fn ctrl_link(ui: &mut Ui, text: &str, target: &str) {
    let color = ui.visuals().hyperlink_color;
    let ctrl = ui.input(|i| i.modifiers.ctrl);
    let r = ui
        .add(egui::Label::new(RichText::new(text).color(color).underline()).sense(Sense::click()))
        .on_hover_cursor(if ctrl { egui::CursorIcon::PointingHand } else { egui::CursorIcon::Default })
        .on_hover_text(format!("{}\nCtrl+click to open", target.strip_prefix("file:///").unwrap_or(target)));
    if r.clicked() && ctrl {
        open_target(ui.ctx(), target);
    }
}

fn resolve_target(s: &str, cwd: &std::path::Path) -> Option<String> {
    let s = s.trim();
    if s.starts_with("https://") || s.starts_with("http://") {
        return (!s.contains(char::is_whitespace)).then(|| s.to_string());
    }
    if s.is_empty() || s.contains('\n') || s.contains('*') || s.len() > 400 {
        return None;
    }
    let mut p = s;
    let mut line: Option<String> = None;
    for _ in 0..2 {
        if let Some((head, tail)) = p.rsplit_once(':') {
            if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit() || c == '-') {
                p = head;
                line = tail.split('-').next().filter(|n| !n.is_empty()).map(str::to_string);
            }
        }
    }
    let b = p.as_bytes();
    let absolute = b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    let relative = !absolute && (p.contains('/') || p.contains('\\') || p.rsplit_once('.').is_some_and(|(n, e)| !n.is_empty() && (1..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric())));
    if !absolute && !relative {
        return None;
    }
    let path = if absolute { std::path::PathBuf::from(p) } else { cwd.join(p) };
    if !path.exists() {
        return None;
    }
    let full = path.to_string_lossy().replace('\\', "/");
    if full.contains(['<', '>']) {
        return None;
    }
    Some(match line {
        Some(n) if path.is_file() => format!("file:///{full}#L{n}"),
        _ => format!("file:///{full}"),
    })
}

fn linkify(text: &str, cwd: &std::path::Path) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    let mut fenced = false;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        if fenced {
            out.push_str(line);
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut prev = ' ';
        let mut bracket = 0i32;
        while i < line.len() {
            let c = line[i..].chars().next().unwrap();
            if c == '[' {
                bracket += 1;
            } else if c == ']' {
                bracket = (bracket - 1).max(0);
            }
            if c == '`' && bracket == 0 && prev != ']' {
                let ticks = line[i..].chars().take_while(|&t| t == '`').count();
                let fence = "`".repeat(ticks);
                if let Some(close) = line[i + ticks..].find(&fence) {
                    let inner = &line[i + ticks..i + ticks + close];
                    let span = &line[i..i + ticks + close + ticks];
                    match resolve_target(inner, cwd) {
                        Some(url) => {
                            out.push('[');
                            out.push_str(span);
                            out.push_str("](<");
                            out.push_str(&url);
                            out.push_str(">)");
                        }
                        None => out.push_str(span),
                    }
                    i += span.len();
                    prev = '`';
                    continue;
                }
            }
            let at_word = matches!(prev, ' ' | '\t' | '\n' | '*' | '_') || i == 0;
            let is_url = line[i..].starts_with("https://") || line[i..].starts_with("http://");
            let is_path = bytes.len() > i + 2 && bytes[i].is_ascii_alphabetic() && bytes[i + 1] == b':' && matches!(bytes[i + 2], b'\\' | b'/');
            if bracket == 0 && at_word && (is_url || is_path) {
                let mut end = i;
                while end < line.len() && !bytes[end].is_ascii_whitespace() && !matches!(bytes[end], b')' | b'>' | b'`' | b'"' | b']' | b'\'' | b',' | b'*') {
                    end += 1;
                }
                let raw = line[i..end].trim_end_matches(['.', ';', '!', '?', ':']);
                if let Some(url) = resolve_target(raw, cwd) {
                    let label = raw.replace('\\', "\\\\").replace('_', "\\_");
                    out.push('[');
                    out.push_str(&label);
                    out.push_str("](<");
                    out.push_str(&url);
                    out.push_str(">)");
                    i += raw.len();
                    prev = 'x';
                    continue;
                }
            }
            out.push(c);
            prev = c;
            i += c.len_utf8();
        }
    }
    out
}

fn tool_input_ui(ui: &mut Ui, name: &str, input: &Value, md: &mut CommonMarkCache) {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or_default();
    match name {
        "Bash" | "PowerShell" => code(ui, s("command"), md),
        "Edit" => {
            diff_block(ui, s("old_string"), RED, "-");
            diff_block(ui, s("new_string"), GREEN, "+");
        }
        "Write" => code(ui, s("content"), md),
        _ => code(ui, &serde_json::to_string_pretty(input).unwrap_or_default(), md),
    }
}

fn code(ui: &mut Ui, text: &str, md: &mut CommonMarkCache) {
    let text = clip(text, 20_000);
    CommonMarkViewer::new().show(ui, md, &format!("```\n{text}\n```"));
}

fn diff_block(ui: &mut Ui, text: &str, color: Color32, sign: &str) {
    if text.is_empty() {
        return;
    }
    let body: String = clip(text, 20_000).lines().map(|l| format!("{sign} {l}\n")).collect();
    Frame::new()
        .fill(color.gamma_multiply(0.12))
        .inner_margin(Margin::same(4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(body.trim_end()).monospace().small().color(color)).wrap());
        });
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…", &s[..end])
}

pub fn thumbs(ui: &mut Ui, images: &[Img], lightbox: &mut Option<Lightbox>) {
    ui.horizontal_wrapped(|ui| {
        for img in images {
            let r = ui.add(
                egui::Image::from_bytes(img.uri.clone(), img.bytes.clone())
                    .fit_to_original_size(1.2)
                    .max_size(THUMB)
                    .corner_radius(4)
                    .sense(Sense::click()),
            );
            image_menu(&r, img);
            activate(ui, r, img, lightbox);
        }
    });
}

/// Draws a play badge over a video's poster frame. No-op for still images.
pub fn play_badge(ui: &Ui, resp: &egui::Response, img: &Img) {
    if img.video.is_none() {
        return;
    }
    let c = resp.rect.center();
    let r = (resp.rect.height().min(resp.rect.width()) * 0.18).clamp(10.0, 26.0);
    let p = ui.painter();
    p.circle_filled(c, r, Color32::from_black_alpha(if resp.hovered() { 200 } else { 150 }));
    let t = r * 0.45;
    p.add(egui::Shape::convex_polygon(
        vec![c + Vec2::new(-t * 0.7, -t), c + Vec2::new(t * 1.1, 0.0), c + Vec2::new(-t * 0.7, t)],
        Color32::WHITE,
        egui::Stroke::NONE,
    ));
}

/// Click handling shared by every thumbnail: opens the lightbox, which plays videos in place.
fn activate(ui: &Ui, r: egui::Response, img: &Img, lightbox: &mut Option<Lightbox>) {
    play_badge(ui, &r, img);
    let r = match &img.video {
        Some(path) => r.on_hover_text(format!("Play {}", path.display())).on_hover_cursor(egui::CursorIcon::PointingHand),
        None => r.on_hover_cursor(egui::CursorIcon::ZoomIn),
    };
    if r.clicked() {
        *lightbox = Some(Lightbox::new(img.clone()));
    }
}

/// Right-click menu on an image or video thumbnail: copy the picture, copy the file itself
/// (pasteable into Explorer, Discord, etc.), or reveal it in Explorer.
pub fn image_menu(resp: &egui::Response, img: &Img) {
    resp.context_menu(|ui| {
        if img.video.is_none() && ui.button("Copy image").clicked() {
            copy_image(img);
            ui.close();
        }
        match &img.path {
            Some(path) => {
                let label = if img.video.is_some() { "Copy video" } else { "Copy file" };
                if ui.button(label).on_hover_text("Paste into chats, Explorer, etc.").clicked() {
                    copy_file(path);
                    ui.close();
                }
                if ui.button("Open file location").clicked() {
                    reveal_in_explorer(path);
                    ui.close();
                }
            }
            None => {
                if ui.button("Copy as file").on_hover_text("Saves a temporary copy and puts that file on the clipboard").clicked() {
                    copy_bytes_as_file(img);
                    ui.close();
                }
            }
        }
        if let Some(path) = &img.video {
            if ui.button("Open in external player").clicked() {
                open_video(path);
                ui.close();
            }
        }
    });
}

/// For images that only exist in memory: writes them to a temp file and copies that file.
fn copy_bytes_as_file(img: &Img) {
    let ext = img.uri.rsplit('.').next().unwrap_or("png");
    let dir = std::env::temp_dir().join("claude-grid-clipboard");
    let name = img.uri.trim_start_matches("bytes://").split('-').next().unwrap_or("image").to_string();
    let path = dir.join(format!("image-{name}.{ext}"));
    if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&path, &img.bytes[..]).is_ok() {
        copy_file(&path);
    }
}

/// Puts the file on the clipboard as a file drop, like Ctrl+C in Explorer.
pub fn copy_file(path: &Path) {
    let native = std::path::PathBuf::from(path.to_string_lossy().replace('/', "\\"));
    if let Ok(mut cb) = arboard::Clipboard::new() {
        let _ = cb.set().file_list(&[native]);
    }
}

/// Opens an Explorer window on the file's folder with the file selected.
pub fn reveal_in_explorer(path: &Path) {
    use std::os::windows::process::CommandExt;
    let native = path.to_string_lossy().replace('/', "\\");
    // explorer parses its own command line: /select, must be followed directly by the quoted path.
    let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{native}\"")).spawn();
}

/// Decodes the image and puts it on the system clipboard, off the UI thread.
pub fn copy_image(img: &Img) {
    let bytes = img.bytes.clone();
    std::thread::spawn(move || {
        let Ok(decoded) = image::load_from_memory(&bytes) else { return };
        let rgba = decoded.into_rgba8();
        let (w, h) = rgba.dimensions();
        let data = arboard::ImageData { width: w as usize, height: h as usize, bytes: rgba.into_raw().into() };
        if let Ok(mut cb) = arboard::Clipboard::new() {
            let _ = cb.set_image(data);
        }
    });
}

fn file_thumb(ui: &mut Ui, path: &Path, img: &Img, lightbox: &mut Option<Lightbox>) {
    ui.vertical(|ui| {
        let r = ui.add(
            egui::Image::from_bytes(img.uri.clone(), img.bytes.clone())
                .fit_to_original_size(1.2)
                .max_size(THUMB)
                .corner_radius(4)
                .sense(Sense::click()),
        );
        image_menu(&r, img);
        let r = if img.video.is_some() { r } else { r.on_hover_text(path.display().to_string()) };
        activate(ui, r, img, lightbox);
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        ui.label(RichText::new(name).small().color(DIM));
    });
}

pub fn lightbox_ui(ctx: &egui::Context, lightbox: &mut Option<Lightbox>) {
    let Some(lb) = lightbox.as_mut() else { return };
    let (prev, next) = ctx.input_mut(|i| {
        let prev = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) | i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
        let next = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) | i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
        (prev, next)
    });
    lb.go(next as isize - prev as isize);
    match lb.items[lb.index].video.clone() {
        Some(path) => {
            if lb.player.as_ref().map(|p| &p.path) != Some(&path) {
                lb.player = crate::video::VideoPlayer::open(ctx, &path);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space)) {
                if let Some(p) = &lb.player {
                    p.toggle();
                }
            }
        }
        None => lb.player = None,
    }
    let has_strip = lb.items.len() > 1;
    let strip_w = if has_strip { LIGHTBOX_STRIP_W + 12.0 } else { 0.0 };
    let area = ctx.content_rect().size() * 0.9 - Vec2::splat(40.0);
    let main = Vec2::new(area.x - strip_w, area.y);
    let resp = egui::Modal::new(egui::Id::unique("lightbox")).show(ctx, |ui| {
        let mut close = false;
        ui.horizontal_top(|ui| {
            let cur = lb.items[lb.index].clone();
            let rect = match (&cur.video, lb.player.as_mut()) {
                (Some(path), Some(player)) => ui.vertical(|ui| video_view(ui, player, &cur, path, main, has_strip)).inner,
                _ => {
                    let image = egui::Image::from_bytes(cur.uri.clone(), cur.bytes.clone()).fit_to_original_size(1.0).max_size(main).sense(Sense::click());
                    let (rect, _) = ui.allocate_exact_size(if has_strip { main } else { image_size(ui, &image, main) }, Sense::hover());
                    let r = ui.put(rect, image);
                    image_menu(&r, &cur);
                    play_badge(ui, &r, &cur);
                    if r.clicked() {
                        match &cur.video {
                            Some(path) => open_video(path),
                            None => close = true,
                        }
                    }
                    rect
                }
            };
            if has_strip {
                let w = 22.0;
                if lb.index > 0 && nav_arrow(ui, rect, true, w).clicked() {
                    lb.go(-1);
                }
                if lb.index + 1 < lb.items.len() && nav_arrow(ui, rect, false, w).clicked() {
                    lb.go(1);
                }
                ui.painter().text(
                    rect.center_bottom() + Vec2::new(0.0, -6.0),
                    egui::Align2::CENTER_BOTTOM,
                    format!("{} / {}", lb.index + 1, lb.items.len()),
                    egui::FontId::monospace(12.0),
                    DIM,
                );
                ui.separator();
                carousel(ui, lb, main.y);
            }
        });
        close
    });
    if resp.inner || resp.should_close() {
        *lightbox = None;
    }
}

const LIGHTBOX_STRIP_W: f32 = 140.0;
const VIDEO_BAR_H: f32 = 34.0;

/// The playing video plus its control bar; returns the video's rect (for the nav arrows).
fn video_view(ui: &mut Ui, player: &mut crate::video::VideoPlayer, img: &Img, path: &Path, max: Vec2, fill: bool) -> egui::Rect {
    let area = Vec2::new(max.x, (max.y - VIDEO_BAR_H).max(60.0));
    let poster = egui::Image::from_bytes(img.uri.clone(), img.bytes.clone());
    let native = player.size().or_else(|| poster.load_and_calc_size(ui, Vec2::splat(f32::INFINITY)));
    let fitted = native.map(|s| s * (area.x / s.x).min(area.y / s.y).min(2.0)).unwrap_or(area);
    let (outer, resp) = ui.allocate_exact_size(if fill { area } else { fitted }, Sense::click());
    let rect = egui::Rect::from_center_size(outer.center(), fitted.min(outer.size()));
    ui.painter().rect_filled(outer, 4, Color32::BLACK);
    let failed = player.failed();
    match player.frame(ui.ctx()) {
        Some(tex) if !failed => {
            ui.painter().image(tex.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
        }
        _ => poster.paint_at(ui, rect),
    }
    if failed {
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Can't play this video in-app. Click to open it in your video player.",
            egui::FontId::proportional(15.0),
            Color32::WHITE,
        );
    } else if player.paused() {
        let fake = egui::Response { rect, ..resp.clone() };
        play_badge(ui, &fake, img);
    }
    image_menu(&resp, img);
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        if failed { open_video(path) } else { player.toggle() }
    }

    ui.horizontal(|ui| {
        ui.set_width(outer.width());
        ui.set_height(VIDEO_BAR_H - 6.0);
        let playing = !player.paused();
        if ui.button(if playing { "⏸" } else { "▶" }).on_hover_text(if playing { "Pause (space)" } else { "Play (space)" }).clicked() {
            player.toggle();
        }
        let (t, dur) = (player.time(), player.duration());
        ui.label(RichText::new(format!("{} / {}", crate::video::clock(t), crate::video::clock(dur))).monospace().color(DIM));
        let muted = player.muted();
        let right = 70.0;
        if dur.is_finite() && dur > 0.0 {
            ui.spacing_mut().slider_width = (ui.available_width() - right).max(40.0);
            let mut pos = t;
            if ui.add(egui::Slider::new(&mut pos, 0.0..=dur).show_value(false)).changed() {
                player.seek(pos);
            }
        }
        if ui.button(if muted { "🔇" } else { "🔊" }).on_hover_text(if muted { "Unmute" } else { "Mute" }).clicked() {
            player.set_muted(!muted);
        }
        if ui.button("↗").on_hover_text("Open in external player").clicked() {
            open_video(path);
        }
    });
    rect
}

/// The size an image will draw at within `max`, falling back to `max` while it loads.
fn image_size(ui: &Ui, image: &egui::Image, max: Vec2) -> Vec2 {
    image.load_and_calc_size(ui, max).unwrap_or(max)
}

fn open_video(path: &Path) {
    // explorer.exe misreads forward-slash paths and opens Documents instead.
    let native = path.to_string_lossy().replace('/', "\\");
    let _ = std::process::Command::new("explorer.exe").arg(native).spawn();
}

/// A round ‹ / › button over the left or right edge of the main lightbox image.
fn nav_arrow(ui: &mut Ui, rect: egui::Rect, left: bool, r: f32) -> egui::Response {
    let x = if left { rect.left() + r + 8.0 } else { rect.right() - r - 8.0 };
    let c = egui::pos2(x, rect.center().y);
    let resp = ui.interact(egui::Rect::from_center_size(c, Vec2::splat(r * 2.0)), ui.scope_id().with(("lightbox_nav", left)), Sense::click());
    let p = ui.painter();
    p.circle_filled(c, r, Color32::from_black_alpha(if resp.hovered() { 210 } else { 140 }));
    p.text(c, egui::Align2::CENTER_CENTER, if left { "‹" } else { "›" }, egui::FontId::proportional(26.0), Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(if left { "Previous (←)" } else { "Next (→)" })
}

/// The vertical strip of every openable item in the pane; clicking one shows it and centers it.
fn carousel(ui: &mut Ui, lb: &mut Lightbox, height: f32) {
    let scroll = std::mem::take(&mut lb.scroll);
    let mut picked = None;
    egui::ScrollArea::vertical().id_salt("lightbox_strip").max_height(height).min_scrolled_height(height).auto_shrink([false, false]).show(ui, |ui| {
        ui.set_width(LIGHTBOX_STRIP_W);
        ui.spacing_mut().item_spacing.y = 8.0;
        for (k, img) in lb.items.iter().enumerate() {
            let r = ui
                .vertical_centered(|ui| {
                    ui.add(
                        egui::Image::from_bytes(img.uri.clone(), img.bytes.clone())
                            .fit_to_original_size(1.0)
                            .max_size(Vec2::new(LIGHTBOX_STRIP_W - 8.0, 110.0))
                            .corner_radius(4)
                            .sense(Sense::click()),
                    )
                })
                .inner;
            play_badge(ui, &r, img);
            if k == lb.index {
                ui.painter().rect_stroke(r.rect.expand(2.0), 4, egui::Stroke::new(2.0, ACCENT), egui::StrokeKind::Outside);
                if scroll {
                    ui.scroll_to_rect(r.rect, Some(egui::Align::Center));
                }
            } else if r.hovered() {
                ui.painter().rect_stroke(r.rect.expand(2.0), 4, egui::Stroke::new(1.0, Color32::from_gray(0x77)), egui::StrokeKind::Outside);
            }
            image_menu(&r, img);
            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                picked = Some(k);
            }
        }
    });
    if let Some(k) = picked {
        lb.index = k;
        lb.scroll = true;
    }
}

pub fn open_target(ctx: &egui::Context, target: &str) {
    match target.strip_prefix("file:///") {
        Some(_) => request_open_file(ctx, target),
        None => ctx.open_url(egui::OpenUrl::new_tab(target)),
    }
}

const OPEN_FILE_KEY: &str = "claude-grid-open-file";
const VIEWER_MAX_BYTES: u64 = 8 * 1024 * 1024;

pub fn request_open_file(ctx: &egui::Context, target: &str) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::NULL.with(OPEN_FILE_KEY), target.to_string()));
}

pub struct FileView {
    path: std::path::PathBuf,
    line: Option<usize>,
    lines: Vec<String>,
    scrolled: bool,
}

pub fn take_open_file(ctx: &egui::Context) -> Option<FileView> {
    let target: String = ctx.data_mut(|d| d.remove_temp(egui::Id::NULL.with(OPEN_FILE_KEY)))?;
    let rest = target.strip_prefix("file:///")?;
    let (path, line) = match rest.rsplit_once("#L") {
        Some((p, n)) => (p, n.parse::<usize>().ok()),
        None => (rest, None),
    };
    let path = std::path::PathBuf::from(path.replace('/', "\\"));
    let open_outside = |p: &std::path::Path| {
        let _ = std::process::Command::new("explorer.exe").arg(p).spawn();
    };
    let is_html = path
        .extension()
        .map(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))
        .unwrap_or(false);
    if is_html && path.is_file() {
        open_in_chrome(&path);
        return None;
    }
    let meta = std::fs::metadata(&path).ok()?;
    if meta.is_dir() || meta.len() > VIEWER_MAX_BYTES {
        open_outside(&path);
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        open_outside(&path);
        return None;
    }
    let lines = String::from_utf8_lossy(&bytes).lines().map(|l| l.replace('\t', "    ")).collect();
    Some(FileView { path, line, lines, scrolled: false })
}

/// Opens a local page in Chrome, falling back to the default browser if Chrome isn't installed.
fn open_in_chrome(path: &Path) {
    let candidates = [
        std::env::var_os("ProgramFiles").map(|p| Path::new(&p).join(r"Google\Chrome\Application\chrome.exe")),
        std::env::var_os("ProgramFiles(x86)").map(|p| Path::new(&p).join(r"Google\Chrome\Application\chrome.exe")),
        std::env::var_os("LOCALAPPDATA").map(|p| Path::new(&p).join(r"Google\Chrome\Application\chrome.exe")),
    ];
    if let Some(chrome) = candidates.into_iter().flatten().find(|p| p.is_file()) {
        if std::process::Command::new(chrome).arg(path).spawn().is_ok() {
            return;
        }
    }
    let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
}

pub fn file_viewer_ui(ctx: &egui::Context, view: &mut Option<FileView>) {
    let Some(v) = view.as_mut() else { return };
    let mut open = true;
    let title = v.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    egui::Window::new(title)
        .id(egui::Id::NULL.with("file_viewer"))
        .open(&mut open)
        .default_size([960.0, 680.0])
        .collapsible(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.small_button("Open").on_hover_text("Open with the default app").clicked() {
                    let _ = std::process::Command::new("explorer.exe").arg(&v.path).spawn();
                }
                if ui.small_button("Show in folder").clicked() {
                    let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{}", v.path.display())).spawn();
                }
                ui.add(egui::Label::new(RichText::new(v.path.display().to_string()).small().color(DIM)).truncate());
            });
            let font = egui::FontId::monospace(13.0);
            let row_h = ui.fonts_mut(|f| f.row_height(&font));
            let gutter = format!("{}", v.lines.len()).len();
            let mut area = egui::ScrollArea::both().auto_shrink([false, false]);
            if !v.scrolled {
                v.scrolled = true;
                if let Some(n) = v.line {
                    area = area.vertical_scroll_offset((n.saturating_sub(6)) as f32 * row_h);
                }
            }
            area.show_rows(ui, row_h, v.lines.len(), |ui, rows| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for k in rows {
                    let target = v.line == Some(k + 1);
                    let mut job = egui::text::LayoutJob::default();
                    job.append(&format!("{:>gutter$}  ", k + 1), 0.0, egui::TextFormat::simple(font.clone(), Color32::from_gray(0x5a)));
                    let color = if target { Color32::WHITE } else { Color32::from_gray(0xd0) };
                    let mut format = egui::TextFormat::simple(font.clone(), color);
                    if target {
                        format.background = Color32::from_rgb(0x26, 0x4f, 0x78);
                    }
                    job.append(&v.lines[k], 0.0, format);
                    job.wrap.max_width = f32::INFINITY;
                    ui.add(egui::Label::new(job).extend());
                }
            });
        });
    if !open {
        *view = None;
    }
}

pub fn fmt_secs(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, (secs % 3600) / 60),
    }
}

pub fn cell_adjust(ui: &Ui) -> f32 {
    let size = ui.style().text_styles[&egui::TextStyle::Monospace].size;
    let font = egui::FontId::monospace(size);
    let advance = ui.fonts_mut(|f| f.glyph_width(&font, 'M'));
    if advance <= 0.0 { 0.0 } else { advance.floor() - advance }
}

enum Segment {
    Md(String),
    Table(Vec<Vec<String>>),
}

fn table_cells(line: &str) -> Vec<String> {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = t.strip_suffix('|').unwrap_or(t);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = t.chars().peekable();
    let mut in_code = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cur.push('|');
                chars.next();
            }
            '`' => {
                in_code = !in_code;
                cur.push(c);
            }
            '|' if !in_code => cells.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    cells.push(cur);
    cells.into_iter().map(|c| c.trim().to_string()).collect()
}

fn is_separator(line: &str) -> bool {
    let t = line.trim();
    t.contains('-') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn split_tables(text: &str) -> Vec<Segment> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut out = Vec::new();
    let mut md = String::new();
    let mut fenced = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        let starts = !fenced && line.trim_start().starts_with('|') && lines.get(i + 1).is_some_and(|n| is_separator(n));
        if !starts {
            md.push_str(line);
            i += 1;
            continue;
        }
        if !md.trim().is_empty() {
            out.push(Segment::Md(std::mem::take(&mut md)));
        }
        md.clear();
        let mut rows = vec![table_cells(line)];
        i += 2;
        while i < lines.len() && lines[i].trim_start().starts_with('|') {
            rows.push(table_cells(lines[i]));
            i += 1;
        }
        out.push(Segment::Table(rows));
    }
    if !md.trim().is_empty() {
        out.push(Segment::Md(md));
    }
    out
}

fn plain_cell(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('[') {
        let Some(mid) = rest[start..].find("](") else { break };
        let Some(end) = rest[start + mid..].find(')') else { break };
        out.push_str(&rest[..start]);
        out.push_str(&rest[start + 1..start + mid]);
        rest = &rest[start + mid + end + 1..];
    }
    out.push_str(rest);
    out.replace("**", "").replace("__", "").replace('`', "").replace("<br>", " ").replace("<br/>", " ")
}

fn wrap_cell(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let mut word = word.to_string();
        while word.chars().count() > width {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            let head: String = word.chars().take(width).collect();
            word = word.chars().skip(width).collect();
            lines.push(head);
        }
        let need = if cur.is_empty() { word.chars().count() } else { cur.chars().count() + 1 + word.chars().count() };
        if need > width && !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&word);
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

fn table_ui(ui: &mut Ui, rows: &[Vec<String>]) {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return;
    }
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|r| (0..cols).map(|c| plain_cell(r.get(c).map(String::as_str).unwrap_or(""))).collect())
        .collect();
    let mut widths: Vec<usize> = (0..cols).map(|c| cells.iter().map(|r| r[c].chars().count()).max().unwrap_or(0).max(1)).collect();
    let cell_px = 9.0;
    let avail = ((ui.available_width() - 4.0) / cell_px).floor() as usize;
    let chrome = cols * 3 + 1;
    let budget = avail.saturating_sub(chrome).max(cols * 4);
    while widths.iter().sum::<usize>() > budget {
        let (k, &w) = widths.iter().enumerate().max_by_key(|(_, w)| **w).unwrap();
        if w <= 4 {
            break;
        }
        widths[k] = w - 1;
    }
    let border = |l: char, m: char, r: char| -> String {
        let mut s = String::new();
        s.push(l);
        for (k, w) in widths.iter().enumerate() {
            s.push_str(&"─".repeat(w + 2));
            s.push(if k + 1 == cols { r } else { m });
        }
        s.push('\n');
        s
    };
    let size = ui.style().text_styles[&egui::TextStyle::Monospace].size;
    let adj = cell_adjust(ui);
    let fmt = |family: egui::FontFamily, color: Color32| egui::TextFormat {
        extra_letter_spacing: adj,
        line_height: Some(19.0),
        ..egui::TextFormat::simple(egui::FontId::new(size, family), color)
    };
    let line_color = Color32::from_gray(0x6a);
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    job.append(&border('┌', '┬', '┐'), 0.0, fmt(egui::FontFamily::Monospace, line_color));
    for (ri, row) in cells.iter().enumerate() {
        let wrapped: Vec<Vec<String>> = row.iter().zip(&widths).map(|(c, w)| wrap_cell(c, *w)).collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        for li in 0..height {
            job.append("│", 0.0, fmt(egui::FontFamily::Monospace, line_color));
            for (ci, w) in widths.iter().enumerate() {
                let text = wrapped[ci].get(li).cloned().unwrap_or_default();
                let pad = w.saturating_sub(text.chars().count());
                let family = if ri == 0 { egui::FontFamily::Name("bold".into()) } else { egui::FontFamily::Monospace };
                let color = if ri == 0 { Color32::WHITE } else { Color32::from_gray(0xcc) };
                job.append(&format!(" {text}{} ", " ".repeat(pad)), 0.0, fmt(family, color));
                job.append("│", 0.0, fmt(egui::FontFamily::Monospace, line_color));
            }
            job.append("\n", 0.0, fmt(egui::FontFamily::Monospace, line_color));
        }
        if ri + 1 < cells.len() {
            job.append(&border('├', '┼', '┤'), 0.0, fmt(egui::FontFamily::Monospace, line_color));
        }
    }
    let bottom = border('└', '┴', '┘');
    job.append(bottom.trim_end(), 0.0, fmt(egui::FontFamily::Monospace, line_color));
    ui.add(egui::Label::new(job).extend());
}
