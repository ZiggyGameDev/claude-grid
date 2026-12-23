use crate::session::{Img, PastSession, PermissionRequest, Session, Status, list_sessions};
use crate::view::{self, ACCENT, BASH, DIM, RED};
use egui::{Color32, Frame, Key, Margin, Modifiers, RichText, Sense, Ui, vec2};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use serde_json::{Value, json};
use std::path::Path;


pub const MODES: [&str; 5] = ["default", "acceptEdits", "plan", "auto", "bypassPermissions"];
const LOCAL_COMMANDS: [(&str, &str); 15] = [
    ("quit", "End this Claude (click the pane to start again)"),
    ("remote-control", "Toggle Remote Control (claude.ai / mobile)"),
    ("status", "Model, mode, folder, session and MCP servers"),
    ("mcp", "MCP servers and their connection state"),
    ("agents", "List the available subagents"),
    ("permissions", "Cycle permission mode (Shift+Tab)"),
    ("clear", "Start a fresh conversation in this pane"),
    ("model", "Switch model (Alt+P)"),
    ("resume", "Restart this pane on its last session"),
    ("exit", "End this Claude"),
    ("verbose", "Toggle full tool output (Ctrl+O)"),
    ("help", "Show keyboard shortcuts"),
    ("rewind", "Pick a prompt to rewind to; optionally restore the files too"),
    ("btw", "Open a side chat without interrupting Claude"),
    ("tasks", "Background tasks: live output, stop"),
];

const PURPLE: Color32 = Color32::from_rgb(0xaf, 0x87, 0xff);

const COLOR_NAMES: [&str; 9] = ["red", "blue", "green", "yellow", "purple", "orange", "pink", "cyan", "default"];
const MCP_ACTIONS: [(&str, &str); 3] = [("reconnect", "Reconnect a server"), ("enable", "Turn a server on"), ("disable", "Turn a server off")];

#[derive(Default)]
pub struct InputState {
    pub text: String,
    pub history: Vec<String>,
    pub hist_pos: Option<usize>,
    pub popup_sel: usize,
    pub popup_dismissed_for: Option<String>,
    pub verbose: bool,
    pub model_picker: bool,
    pub rewind_picker: bool,
    pub rewind_sel: usize,
    pub rewind_confirm: bool,
    pub tasks_panel: bool,
    pub task_sel: Option<String>,
    pub task_polled: Option<std::time::Instant>,
    pub picker_sel: Option<usize>,
    pub color: Option<Color32>,
    pub pending_send: Option<String>,
    pub resume_list: Option<std::sync::Arc<std::sync::Mutex<Option<Vec<PastSession>>>>>,
    pub resume_filter: String,
    pub resume_sel: usize,
    pub help: bool,
    pub files: Option<Vec<String>>,
    pub card_sel: usize,
    pub card_text: String,
    pub q_index: usize,
    pub q_answers: Vec<Vec<usize>>,
    pub q_other: Vec<String>,
}

pub enum FooterAction {
    Clear,
    Resume,
    ResumeId(String),
    Stop,
}

pub fn mode_label(mode: &str) -> Option<(&'static str, Color32)> {
    match mode {
        "acceptEdits" => Some(("⏵⏵ accept edits on", Color32::from_rgb(0xaf, 0x87, 0xff))),
        "plan" => Some(("⏸ plan mode on", Color32::from_rgb(0x48, 0x96, 0x8c))),
        "auto" => Some(("⏵⏵ auto mode on", Color32::from_rgb(0xe5, 0xc0, 0x7b))),
        "bypassPermissions" => Some(("⏵⏵ bypass permissions on", Color32::from_rgb(0xff, 0x6b, 0x80))),
        _ => None,
    }
}

fn parse_color(name: &str) -> Option<Color32> {
    Some(match name.trim() {
        "red" => Color32::from_rgb(0xe0, 0x5a, 0x5a),
        "blue" => Color32::from_rgb(0x3b, 0x78, 0xff),
        "green" => Color32::from_rgb(0x4e, 0xba, 0x65),
        "yellow" => Color32::from_rgb(0xe5, 0xc0, 0x7b),
        "purple" => Color32::from_rgb(0xaf, 0x87, 0xff),
        "orange" => Color32::from_rgb(0xef, 0x8c, 0x2b),
        "pink" => Color32::from_rgb(0xff, 0x6b, 0xb0),
        "cyan" => Color32::from_rgb(0x48, 0xc8, 0xd8),
        _ => return None,
    })
}

pub fn cycle_mode(session: &mut Session) {
    let i = MODES.iter().position(|m| *m == session.permission_mode).unwrap_or(0);
    let next = MODES[(i + 1) % MODES.len()];
    session.set_permission_mode(next);
}

enum Suggestion {
    Command { name: String, hint: String, description: String },
    File(String),
    Arg { value: String, description: String },
}

impl Suggestion {
    fn completion(&self) -> String {
        match self {
            Suggestion::Command { name, .. } => format!("/{name} "),
            Suggestion::File(p) => format!("@{p} "),
            Suggestion::Arg { value, .. } => format!("{value} "),
        }
    }
}

fn suggestions(inp: &mut InputState, session: &Session) -> Vec<Suggestion> {
    let text = inp.text.as_str();
    if let Some(query) = text.strip_prefix('/') {
        if let Some((cmd, rest)) = query.split_once(char::is_whitespace) {
            return arg_suggestions(cmd, rest.trim_start(), session);
        }
        let q = query.to_lowercase();
        let mut out: Vec<Suggestion> = LOCAL_COMMANDS
            .iter()
            .map(|(n, d)| Suggestion::Command { name: n.to_string(), hint: String::new(), description: d.to_string() })
            .chain(session.commands.iter().filter(|c| !LOCAL_COMMANDS.iter().any(|(n, _)| *n == c.name)).map(|c| {
                Suggestion::Command { name: c.name.clone(), hint: c.hint.clone(), description: c.description.clone() }
            }))
            .filter(|s| matches!(s, Suggestion::Command { name, .. } if name.to_lowercase().contains(&q)))
            .collect();
        out.sort_by_key(|s| match s {
            Suggestion::Command { name, .. } => !name.to_lowercase().starts_with(&q),
            _ => true,
        });
        out.truncate(8);
        return out;
    }
    let token = text.rsplit(char::is_whitespace).next().unwrap_or_default();
    let Some(query) = token.strip_prefix('@') else { return Vec::new() };
    let files = inp.files.get_or_insert_with(|| list_files(&session.cwd));
    let q = query.to_lowercase().replace('\\', "/");
    let mut hits: Vec<(bool, &String)> = files
        .iter()
        .filter(|f| f.to_lowercase().contains(&q))
        .map(|f| (!f.rsplit('/').next().unwrap_or(f).to_lowercase().contains(&q), f))
        .take(400)
        .collect();
    hits.sort_by_key(|(name_miss, f)| (*name_miss, f.len()));
    hits.into_iter().take(8).map(|(_, f)| Suggestion::File(f.clone())).collect()
}

fn arg_suggestions(cmd: &str, rest: &str, session: &Session) -> Vec<Suggestion> {
    let arg = |value: &str, description: &str| Suggestion::Arg { value: value.to_string(), description: description.to_string() };
    let matches = |value: &str, q: &str| value.to_lowercase().starts_with(&q.to_lowercase());
    let mut out: Vec<Suggestion> = match cmd {
        "model" => session.models.iter().filter(|m| matches(&m.value, rest)).map(|m| arg(&m.value, &m.description)).collect(),
        "color" => COLOR_NAMES.iter().filter(|c| matches(c, rest)).map(|c| arg(c, "")).collect(),
        "mcp" => match rest.split_once(char::is_whitespace) {
            None => MCP_ACTIONS.iter().filter(|(a, _)| matches(a, rest)).map(|(a, d)| arg(a, d)).collect(),
            Some((_, server)) => session
                .mcp_servers
                .iter()
                .filter(|m| matches(&m.name, server.trim_start()))
                .map(|m| arg(&m.name, &m.status))
                .collect(),
        },
        _ => Vec::new(),
    };
    if out.len() == 1 && matches!(&out[0], Suggestion::Arg { value, .. } if value.eq_ignore_ascii_case(rest.rsplit(char::is_whitespace).next().unwrap_or_default())) {
        out.clear();
    }
    out.truncate(8);
    out
}

fn list_files(cwd: &Path) -> Vec<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.args(["ls-files", "--cached", "--others", "--exclude-standard"]).current_dir(cwd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    if let Ok(out) = cmd.output() {
        if out.status.success() {
            return String::from_utf8_lossy(&out.stdout).lines().take(200_000).map(str::to_string).collect();
        }
    }
    let mut out = Vec::new();
    let mut stack = vec![cwd.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || matches!(name.as_str(), "node_modules" | "target" | "Binaries" | "Intermediate" | "Saved" | "DerivedDataCache") {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(rel) = p.strip_prefix(cwd) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
            if out.len() > 50_000 {
                return out;
            }
        }
    }
    out
}

pub struct FooterCtx<'a> {
    pub inp: &'a mut InputState,
    pub attachments: &'a mut Vec<(Img, &'static str)>,
    pub session: &'a mut Session,
    pub md: &'a mut CommonMarkCache,
    pub focused: bool,
    pub focus_request: &'a mut bool,
    pub input_id: egui::Id,
}

fn rewind_into_box(ui: &Ui, inp: &mut InputState, session: &mut Session, input_id: egui::Id) {
    let Some(text) = session.rewind_last() else { return };
    inp.text = text;
    inp.hist_pos = None;
    move_cursor_to_end(ui, input_id, &inp.text);
}

fn move_cursor_to_end(ui: &Ui, input_id: egui::Id, text: &str) {
    let mut state = egui::TextEdit::load_state(ui.ctx(), input_id).unwrap_or_default();
    let end = egui::text::CCursor::new(text.chars().count());
    state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
    state.store(ui.ctx(), input_id);
}

pub fn footer(ui: &mut Ui, f: FooterCtx) -> Option<FooterAction> {
    let FooterCtx { inp, attachments, session, md, focused, focus_request, input_id } = f;
    let action = body(ui, inp, attachments, session, md, focused, focus_request, input_id);
    if session.send_now.take() {
        session.send_queued_now();
    }
    if session.continue_now.take() {
        session.continue_turn();
    }
    if focused && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        // Overlays close first, so esc in a /btw chat (usually open while Claude works) doesn't interrupt.
        if inp.help || inp.model_picker || inp.tasks_panel {
            inp.help = false;
            inp.model_picker = false;
            inp.tasks_panel = false;
        } else if let Some(side) = session.side.as_mut() {
            if side.text.is_empty() {
                session.side = None;
                *focus_request = true;
                ui.ctx().request_repaint();
            } else {
                side.text.clear();
            }
        } else if session.status == Status::Busy {
            session.interrupt();
        } else if !inp.text.is_empty() {
            inp.text.clear();
        } else if !session.rewinding() && !session.prompts().is_empty() {
            inp.rewind_confirm = true;
        }
    }
    status_line(ui, session, inp);
    action
}

fn rewind_confirm(ui: &mut Ui, inp: &mut InputState, session: &mut Session, input_id: egui::Id, focused: bool) {
    let last = session.prompts().pop();
    let Some(last) = last.filter(|_| !session.rewinding()) else {
        inp.rewind_confirm = false;
        return;
    };
    let (mut yes, mut no) = if focused { ui.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::Enter), i.consume_key(Modifiers::NONE, Key::Escape))) } else { (false, false) };
    Frame::new()
        .fill(Color32::from_gray(0x18))
        .stroke(egui::Stroke::new(1.0, Color32::from_rgb(0xe5, 0xc0, 0x7b)))
        .inner_margin(Margin::same(8))
        .corner_radius(4)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Rewind to before the last prompt?").strong());
            ui.add(egui::Label::new(RichText::new(format!("❯ {}", last.text)).monospace().color(Color32::from_gray(0xc8))).truncate());
            ui.horizontal(|ui| {
                yes |= ui.button("Rewind (enter)").clicked();
                no |= ui.button("Cancel (esc)").clicked();
            });
        });
    if yes {
        inp.rewind_confirm = false;
        rewind_into_box(ui, inp, session, input_id);
    } else if no {
        inp.rewind_confirm = false;
    }
}

fn rewind_picker(ui: &mut Ui, inp: &mut InputState, session: &mut Session, input_id: egui::Id) {
    let prompts: Vec<_> = session.prompts().into_iter().rev().collect();
    let n = prompts.len();
    let mut sel = inp.rewind_sel.min(n.saturating_sub(1));
    let mut chosen: Option<(usize, bool)> = None;
    let mut close = false;
    ui.input_mut(|i| {
        if i.consume_key(Modifiers::NONE, Key::ArrowDown) && n > 0 {
            sel = (sel + 1) % n;
        }
        if i.consume_key(Modifiers::NONE, Key::ArrowUp) && n > 0 {
            sel = (sel + n - 1) % n;
        }
        if i.consume_key(Modifiers::CTRL, Key::Enter) && n > 0 {
            chosen = Some((sel, true));
        }
        if i.consume_key(Modifiers::NONE, Key::Enter) && n > 0 {
            chosen = Some((sel, false));
        }
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            close = true;
        }
    });
    Frame::new()
        .fill(Color32::from_gray(0x18))
        .stroke(egui::Stroke::new(1.0, Color32::from_rgb(0x3b, 0x78, 0xff)))
        .inner_margin(Margin::same(8))
        .corner_radius(4)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Rewind to before a prompt").strong());
            ui.label(RichText::new("↑↓ pick · enter rewinds the conversation · ctrl+enter also restores files · esc closes").small().color(DIM));
            if n == 0 {
                ui.label(RichText::new("No prompts to rewind to").small().color(DIM));
            }
            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                for (k, p) in prompts.iter().enumerate() {
                    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
                    let resp = ui.interact(rect, ui.make_persistent_id(("rewind_row", k)), Sense::click());
                    if resp.hovered() && mouse_moved(ui) {
                        sel = k;
                    }
                    if k == sel {
                        ui.painter().rect_filled(rect, 3, Color32::from_rgb(0x26, 0x3a, 0x5c));
                    }
                    if resp.clicked() {
                        chosen = Some((k, ui.input(|i| i.modifiers.ctrl)));
                    }
                    let color = if k == sel { Color32::WHITE } else { Color32::from_gray(0xc8) };
                    let galley = ui.painter().layout_no_wrap(format!("❯ {}", p.text), egui::FontId::monospace(13.0), color);
                    ui.painter().with_clip_rect(rect).galley(egui::pos2(rect.left() + 6.0, rect.center().y - galley.size().y / 2.0), galley, color);
                }
            });
        });
    inp.rewind_sel = sel;
    if close {
        inp.rewind_picker = false;
    }
    let Some((k, files)) = chosen else { return };
    inp.rewind_picker = false;
    if let Some(text) = session.rewind_to(prompts[k].pos, files) {
        inp.text = text;
        inp.hist_pos = None;
        move_cursor_to_end(ui, input_id, &inp.text);
    }
}

fn tasks_panel(ui: &mut Ui, inp: &mut InputState, session: &mut Session) {
    const POLL: std::time::Duration = std::time::Duration::from_secs(1);
    let mut close = false;
    let mut toggle: Option<String> = None;
    let mut stop: Option<String> = None;
    Frame::new()
        .fill(Color32::from_gray(0x18))
        .stroke(egui::Stroke::new(1.0, Color32::from_rgb(0x8f, 0xb8, 0xff)))
        .inner_margin(Margin::same(8))
        .corner_radius(4)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("Background tasks").strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("✕").clicked() {
                        close = true;
                    }
                });
            });
            if session.background.is_empty() {
                ui.label(RichText::new("Nothing running in the background").small().color(DIM));
            }
            for t in &session.background {
                let secs = t.start.elapsed().map(|d| d.as_secs()).unwrap_or(0);
                let open = inp.task_sel.as_deref() == Some(t.id.as_str());
                ui.horizontal(|ui| {
                    if ui.small_button(if open { "▾ output" } else { "▸ output" }).clicked() {
                        toggle = Some(t.id.clone());
                    }
                    if ui.small_button("stop").clicked() {
                        stop = Some(t.id.clone());
                    }
                    ui.add(egui::Label::new(RichText::new(format!("{} · {}", t.desc, crate::view::fmt_secs(secs))).small().color(Color32::from_rgb(0x8f, 0xb8, 0xff))).truncate());
                });
            }
            let Some(id) = inp.task_sel.clone() else { return };
            if inp.task_polled.is_none_or(|t| t.elapsed() >= POLL) {
                session.request_task_output(&id);
                inp.task_polled = Some(std::time::Instant::now());
            }
            ui.ctx().request_repaint_after(POLL);
            let output = session.task_output.get(&id).map(String::as_str).unwrap_or("…");
            let mut start = output.len().saturating_sub(20_000);
            while !output.is_char_boundary(start) {
                start += 1;
            }
            egui::ScrollArea::vertical().id_salt(("task_out", &id)).max_height(220.0).stick_to_bottom(true).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(&output[start..]).monospace().small().color(Color32::from_gray(0xc8))).wrap());
            });
        });
    if close {
        inp.tasks_panel = false;
    }
    if let Some(id) = toggle {
        inp.task_sel = if inp.task_sel.as_deref() == Some(id.as_str()) { None } else { Some(id) };
        inp.task_polled = None;
    }
    if let Some(id) = stop {
        session.stop_task(&id);
    }
}

/// The /btw box has its own id so its cursor and undo history stay apart from the main draft's.
pub fn side_input_id(input_id: egui::Id) -> egui::Id {
    input_id.with("btw")
}

fn side_chat(ui: &mut Ui, session: &mut Session, md: &mut CommonMarkCache, focused: bool, focus_request: &mut bool, input_id: egui::Id, has_attachments: bool) {
    let has_input = session.side_has_input();
    let Some(side) = session.side.as_mut() else { return };
    let waiting = side.waiting();
    let mut close = false;
    let mut submit = false;
    Frame::new()
        .fill(Color32::from_gray(0x16))
        .stroke(egui::Stroke::new(1.0, PURPLE))
        .inner_margin(Margin::same(8))
        .corner_radius(4)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("btw · side chat, Claude's main work carries on").small().color(PURPLE));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = ui.small_button("✕").on_hover_text("Close the side chat (esc)").clicked();
                });
            });
            let scroll = std::mem::take(&mut side.scroll);
            let max_h = (ui.ctx().content_rect().height() * 0.3).min(280.0);
            // The footer's rect is last frame's height; the minimum lets the chat grow past it at once.
            egui::ScrollArea::vertical().id_salt(("side", input_id)).max_height(max_h).min_scrolled_height(max_h).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let last = side.questions.len().saturating_sub(1);
                for (k, q) in side.questions.iter().enumerate() {
                    let r = ui.add(egui::Label::new(RichText::new(format!("❯ {}", q.question)).monospace().color(PURPLE)).wrap());
                    if scroll && k == last {
                        r.scroll_to_me(Some(egui::Align::TOP));
                    }
                    match &q.answer {
                        None if !has_input => {
                            ui.label(RichText::new("Claude stopped before answering").small().color(RED));
                        }
                        None => {
                            ui.label(RichText::new("thinking…").small().color(DIM));
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                        }
                        Some(a) if q.failed => {
                            ui.label(RichText::new(a).small().color(RED));
                        }
                        Some(a) => {
                            ui.push_id(("side", q.question.as_str(), k), |ui| CommonMarkViewer::new().show(ui, md, a));
                        }
                    }
                    ui.add_space(4.0);
                }
            });
            if !has_input {
                return;
            }
            if has_attachments {
                ui.label(RichText::new("Side chats can't take images; attached ones wait for the main box").small().color(DIM));
            }
            let id = side_input_id(input_id);
            if ui.memory(|m| m.has_focus(id)) {
                ui.input_mut(|i| {
                    i.consume_key(Modifiers::NONE, Key::Tab);
                    if i.consume_key(Modifiers::CTRL, Key::J) {
                        side.text.push('\n');
                    }
                    submit = !i.modifiers.shift && i.consume_key(Modifiers::NONE, Key::Enter);
                });
            }
            let hint = match (waiting, side.questions.is_empty()) {
                (true, _) => "❯ waiting for the answer…  (esc closes)",
                (_, true) => "❯ ask a side question…  (esc closes)",
                _ => "❯ follow up…  (esc closes)",
            };
            input_box(ui, &mut side.text, id, hint.to_string(), Color32::from_gray(0xe8), if focused { PURPLE } else { Color32::from_gray(0x2a) });
            if focused && *focus_request {
                ui.memory_mut(|m| m.request_focus(id));
                *focus_request = false;
            }
        });
    if close {
        session.side = None;
        *focus_request = true;
        ui.ctx().request_repaint();
    } else if submit && !waiting {
        // While an answer is pending the draft stays put: a follow-up needs that answer as history.
        let text = side.text.trim();
        let question = text.strip_prefix("/btw ").unwrap_or(text).trim().to_string();
        if !question.is_empty() {
            side.text.clear();
            session.ask_side(question);
            ui.ctx().request_repaint();
        }
    }
}

fn input_box(ui: &mut Ui, text: &mut String, id: egui::Id, hint: String, text_color: Color32, border: Color32) {
    let edit = egui::TextEdit::multiline(text)
        .id(id)
        .hint_text(hint)
        .desired_rows(1)
        .desired_width(f32::INFINITY)
        // Keep Tab (so focus doesn't move to a pane button) and Escape: egui drops focus on a bare
        // Escape otherwise, but here Escape clears the text / interrupts, and the box should stay
        // ready for typing.
        .event_filter(egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, tab: true, escape: true })
        .text_color(text_color)
        .frame(
            Frame::new()
                .fill(Color32::from_gray(0x14))
                .stroke(egui::Stroke::new(1.0, border))
                .inner_margin(Margin::same(7))
                .corner_radius(4),
        )
        .font(egui::TextStyle::Monospace);
    egui::ScrollArea::vertical().id_salt(("inputscroll", id)).max_height(180.0).show(ui, |ui| {
        ui.add(edit);
    });
}

#[allow(clippy::too_many_arguments)]
fn body(
    ui: &mut Ui,
    inp: &mut InputState,
    attachments: &mut Vec<(Img, &'static str)>,
    session: &mut Session,
    md: &mut CommonMarkCache,
    focused: bool,
    focus_request: &mut bool,
    input_id: egui::Id,
) -> Option<FooterAction> {
    let mut action = None;

    if !session.pending.is_empty() {
        permission_card(ui, inp, session, md, focused);
        return None;
    }

    if inp.model_picker {
        model_picker(ui, inp, session);
        return None;
    }
    if inp.resume_list.is_some() {
        return resume_picker(ui, inp, session.session_id.as_deref());
    }
    if inp.rewind_picker {
        rewind_picker(ui, inp, session, input_id);
        // The box wasn't drawn while the panel was up, so it lost focus; hand it back on close.
        if !inp.rewind_picker {
            *focus_request = true;
            ui.ctx().request_repaint();
        }
        return None;
    }
    if inp.rewind_confirm {
        rewind_confirm(ui, inp, session, input_id, focused);
        if !inp.rewind_confirm {
            *focus_request = true;
            ui.ctx().request_repaint();
        }
        return None;
    }
    if inp.tasks_panel {
        tasks_panel(ui, inp, session);
    }
    if inp.help {
        help_panel(ui);
    }
    if session.side.is_some() {
        let only_box = session.side_has_input();
        side_chat(ui, session, md, focused, focus_request, input_id, !attachments.is_empty());
        if only_box {
            return None;
        }
    }

    let has_focus = ui.memory(|m| m.has_focus(input_id));
    let sugg = if has_focus && inp.popup_dismissed_for.as_deref() != Some(inp.text.as_str()) {
        suggestions(inp, session)
    } else {
        Vec::new()
    };
    if inp.popup_sel >= sugg.len() {
        inp.popup_sel = 0;
    }

    let mut submit = false;
    let mut fresh_enter = false;
    let mut cursor_to_end = false;
    let offer = session.suggestion.as_deref().filter(|_| inp.text.is_empty() && attachments.is_empty() && session.status == Status::Idle);
    if has_focus {
        ui.input_mut(|i| {
            if !sugg.is_empty() {
                if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    inp.popup_sel = (inp.popup_sel + 1) % sugg.len();
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    inp.popup_sel = (inp.popup_sel + sugg.len() - 1) % sugg.len();
                }
                if i.consume_key(Modifiers::NONE, Key::Escape) {
                    inp.popup_dismissed_for = Some(inp.text.clone());
                }
                let tab = i.consume_key(Modifiers::NONE, Key::Tab);
                let enter = i.key_pressed(Key::Enter) && !i.modifiers.shift;
                if let Some(s) = sugg.get(inp.popup_sel) {
                    let completion = s.completion();
                    let exact = inp.text.trim_end() == completion.trim_end();
                    if tab || (enter && !exact) {
                        i.consume_key(Modifiers::NONE, Key::Enter);
                        replace_last_token(&mut inp.text, &completion);
                    }
                }
            } else if let Some(text) = offer.filter(|_| i.consume_key(Modifiers::NONE, Key::Tab)) {
                inp.text = text.to_string();
                cursor_to_end = true;
            } else if !inp.text.contains('\n') {
                let up = i.consume_key(Modifiers::NONE, Key::ArrowUp);
                let down = i.consume_key(Modifiers::NONE, Key::ArrowDown);
                if up && !inp.history.is_empty() {
                    let pos = inp.hist_pos.map(|p| p.saturating_sub(1)).unwrap_or(inp.history.len() - 1);
                    inp.hist_pos = Some(pos);
                    inp.text = inp.history[pos].clone();
                }
                if down {
                    if let Some(p) = inp.hist_pos {
                        if p + 1 < inp.history.len() {
                            inp.hist_pos = Some(p + 1);
                            inp.text = inp.history[p + 1].clone();
                        } else {
                            inp.hist_pos = None;
                            inp.text.clear();
                        }
                    }
                }
            }
            // The input locks Tab focus (so egui doesn't move focus to a pane button that Enter
            // would then press); swallow any Tab left over so it doesn't insert a '\t' either.
            i.consume_key(Modifiers::NONE, Key::Tab);
            if i.consume_key(Modifiers::CTRL, Key::J) {
                inp.text.push('\n');
            }
            // A held Enter repeats; only a new press may count as "send the queued message now".
            fresh_enter = i.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, .. }));
            submit = i.consume_key(Modifiers::NONE, Key::Enter);
        });
    }

    if !sugg.is_empty() {
        if let Some((k, clicked)) = suggestion_popup(ui, &sugg, inp.popup_sel) {
            inp.popup_sel = k;
            if clicked {
                replace_last_token(&mut inp.text, &sugg[k].completion());
                *focus_request = true;
            }
        }
    }

    if !attachments.is_empty() {
        let mut remove = None;
        ui.horizontal(|ui| {
            for (k, (img, _)) in attachments.iter().enumerate() {
                let r = ui.add(
                    egui::Image::from_bytes(img.uri.clone(), img.bytes.clone())
                        .fit_to_original_size(1.0)
                        .max_size(vec2(96.0, 64.0))
                        .corner_radius(3)
                        .sense(Sense::click()),
                );
                crate::view::image_menu(&r, img);
                if r.on_hover_text("Click to remove · right-click to copy").clicked() {
                    remove = Some(k);
                }
            }
        });
        if let Some(k) = remove {
            attachments.remove(k);
        }
    }

    let bash_mode = inp.text.starts_with('!');
    let border = if bash_mode { BASH } else if focused { Color32::from_gray(0x55) } else { Color32::from_gray(0x2a) };
    let hint = match (session.status, offer) {
        (Status::Exited, _) => "❯ Claude stopped: type a message or press Enter to start it again".to_string(),
        (Status::Busy, _) if session.queued_count() > 0 => "❯ press Enter to send your queued message now, or type another…".to_string(),
        (Status::Busy, _) => "❯ queue a message…".to_string(),
        (_, Some(text)) => format!("❯ {text}  (tab to use)"),
        _ => "❯ message Claude…  (/ commands · @ files · ! shell · ? shortcuts)".to_string(),
    };
    if cursor_to_end {
        move_cursor_to_end(ui, input_id, &inp.text);
    }
    input_box(ui, &mut inp.text, input_id, hint, if bash_mode { BASH } else { Color32::from_gray(0xe8) }, border);
    if focused && *focus_request {
        ui.memory_mut(|m| m.request_focus(input_id));
        *focus_request = false;
    }

    if inp.text == "?" && has_focus {
        inp.help = true;
        inp.text.clear();
    }

    if !submit || session.rewinding() {
        return action;
    }
    if session.status == Status::Exited && !inp.text.trim_start().starts_with('/') {
        let text = inp.text.trim().to_string();
        inp.text.clear();
        if !text.is_empty() {
            inp.history.push(text.clone());
            inp.pending_send = Some(text);
        }
        return Some(FooterAction::Resume);
    }
    let text = inp.text.trim().to_string();
    if text.is_empty() && attachments.is_empty() {
        if fresh_enter {
            session.send_queued_now();
        }
        return action;
    }
    if !text.is_empty() {
        inp.history.retain(|h| h != &text);
        inp.history.push(text.clone());
    }
    inp.hist_pos = None;
    inp.text.clear();
    inp.help = false;

    if let Some(cmd) = text.strip_prefix('!') {
        session.run_bash(cmd.trim().to_string());
        return action;
    }
    if let Some(rest) = text.strip_prefix('/') {
        let (name, arg) = rest.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((rest, ""));
        match name {
            "clear" | "new" => action = Some(FooterAction::Clear),
            "resume" | "continue" if !arg.is_empty() => action = Some(FooterAction::ResumeId(arg.to_string())),
            "resume" | "continue" => open_resume_picker(inp, &session.cwd, ui.ctx()),
            "exit" | "quit" => action = Some(FooterAction::Stop),
            "rewind" => {
                inp.rewind_picker = true;
                inp.rewind_sel = 0;
            }
            "btw" if session.status == Status::Exited => session.info("Claude is stopped; start it again to use /btw".into()),
            "btw" => {
                if arg.is_empty() {
                    session.side.get_or_insert_default();
                } else {
                    session.ask_side(arg.to_string());
                }
                *focus_request = true;
                ui.ctx().request_repaint();
            }
            "tasks" | "bashes" => inp.tasks_panel = true,
            "mcp" if !arg.is_empty() => {
                let (op, server) = arg.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((arg, ""));
                match (op, server.is_empty()) {
                    ("reconnect", false) => session.mcp_reconnect(server),
                    ("enable", false) => session.mcp_toggle(server, true),
                    ("disable", false) => session.mcp_toggle(server, false),
                    _ => session.info("Usage: /mcp reconnect|enable|disable <server>".into()),
                }
            }
            "verbose" => inp.verbose = !inp.verbose,
            "help" => inp.help = !inp.help,
            "model" if arg.is_empty() => {
                inp.model_picker = true;
                inp.picker_sel = None;
            }
            "model" => session.set_model(arg),
            "status" => {
                let text = format!(
                    "Status\n  model: {}\n  mode: {}\n  folder: {}\n  session: {}\n  MCP: {}",
                    session.current_model_display(),
                    session.permission_mode,
                    session.cwd.display(),
                    session.session_id.clone().unwrap_or_default(),
                    session.mcp_servers.iter().map(|m| format!("{} ({})", m.name, m.status)).collect::<Vec<_>>().join(", ")
                );
                session.info(text);
            }
            "mcp" => {
                let mut text = format!("{} MCP servers", session.mcp_servers.len());
                for m in &session.mcp_servers {
                    let mark = if m.status == "connected" { "✔" } else { "…" };
                    text.push_str(&format!("\n  {mark} {}  {}", m.name, m.status));
                }
                session.info(text);
            }
            "agents" => {
                let text = format!("Available agents\n  {}", session.agents.join("\n  "));
                session.info(text);
            }
            "permissions" | "mode" => {
                cycle_mode(session);
                let m = session.permission_mode.clone();
                session.info(format!("Permission mode: {m}"));
            }
            "remote-control" | "rc" => {
                let on = session.remote_url.is_none();
                session.set_remote(on);
                session.info(if on { "Remote Control on".into() } else { "Remote Control off".into() });
            }
            "color" => {
                inp.color = parse_color(arg);
                session.send(text, std::mem::take(attachments));
            }
            _ => session.send(text, std::mem::take(attachments)),
        }
        return action;
    }
    session.send(text, std::mem::take(attachments));
    action
}

fn replace_last_token(text: &mut String, completion: &str) {
    if text.starts_with('/') && !text.contains(char::is_whitespace) {
        *text = completion.to_string();
        return;
    }
    let cut = text.rfind(char::is_whitespace).map(|i| i + 1).unwrap_or(0);
    text.truncate(cut);
    text.push_str(completion);
}

fn suggestion_popup(ui: &mut Ui, sugg: &[Suggestion], sel: usize) -> Option<(usize, bool)> {
    let mut out = None;
    Frame::new().fill(Color32::from_gray(0x18)).inner_margin(Margin::same(4)).corner_radius(4).show(ui, |ui| {
        ui.set_width(ui.available_width());
        for (k, s) in sugg.iter().enumerate() {
            let active = k == sel;
            let color = if active { Color32::from_rgb(0xb1, 0xb9, 0xf9) } else { Color32::from_gray(0xb0) };
            let line = match s {
                Suggestion::Command { name, hint, description } => {
                    let hint = if hint.is_empty() { String::new() } else { format!(" {hint}") };
                    let desc: String = description.chars().take(110).collect();
                    format!("/{name}{hint}   {desc}")
                }
                Suggestion::File(p) => format!("+ {p}"),
                Suggestion::Arg { value, description } => format!("{value}   {description}"),
            };
            let r = ui.add(egui::Label::new(RichText::new(line).monospace().small().color(color)).truncate().sense(Sense::click()));
            if r.clicked() {
                out = Some((k, true));
            } else if r.hovered() && mouse_moved(ui) && !active {
                out = Some((k, false));
            }
        }
    });
    out
}

pub fn mouse_moved(ui: &Ui) -> bool {
    ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO)
}

fn status_line(ui: &mut Ui, session: &Session, inp: &mut InputState) {
    let mode = mode_label(&session.permission_mode).filter(|_| session.permission_mode != "bypassPermissions");
    ui.horizontal(|ui| {
        let right = ui.max_rect().right();
        let top = ui.cursor().top();
        let left = ui.cursor().left();
        if session.loading_history {
            ui.label(RichText::new("loading conversation…").small().color(DIM));
        }
        match session.status {
            Status::Busy => {
                let t = ui.input(|i| i.time);
                let glyphs = ["·", "✢", "✳", "✶", "✻", "✽", "✻", "✶", "✳", "✢"];
                let window_focused = ui.input(|i| i.viewport().focused != Some(false));
                let fps = if window_focused { 4.0 } else { 1.0 };
                let glyph = glyphs[((t * fps) as usize) % glyphs.len()];
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(1.0 / fps));
                let secs = session.busy_since.map(|t| t.elapsed().as_secs()).unwrap_or(0);
                let tokens = if session.out_tokens >= 1000 {
                    format!("{:.1}k", session.out_tokens as f64 / 1000.0)
                } else {
                    session.out_tokens.to_string()
                };
                let running: Vec<(&str, u64)> = session
                    .entries
                    .iter()
                    .filter_map(|e| match e {
                        crate::session::Entry::Tool { id, name, result: None, .. } => {
                            session.tool_started.get(id).map(|t| (name.as_str(), t.elapsed().as_secs()))
                        }
                        _ => None,
                    })
                    .collect();
                let verb = if session.activity.as_deref() == Some("compacting") {
                    "Compacting conversation…".to_string()
                } else if let Some((_, hook)) = session.hooks.last() {
                    format!("Running {hook} hook…")
                } else if !session.pending.is_empty() {
                    "Waiting for your answer…".to_string()
                } else if running.len() == 1 {
                    format!("Running {}… {}", running[0].0, crate::view::fmt_secs(running[0].1))
                } else if running.len() > 1 {
                    format!("Running {} tools…", running.len())
                } else {
                    const VERBS: [&str; 12] = [
                        "Thinking", "Pondering", "Cerebrating", "Germinating", "Crunching", "Brewing", "Mulling", "Noodling", "Percolating",
                        "Ruminating", "Tinkering", "Synthesizing",
                    ];
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    session.busy_since.hash(&mut h);
                    let k = h.finish() as usize % VERBS.len();
                    format!("{}…", VERBS[k])
                };
                ui.label(RichText::new(format!("{glyph} {verb}")).color(ACCENT));
                let queued = session.queued_count();
                if queued > 0 {
                    ui.label(RichText::new(format!("({} · ↓ {tokens} tokens)", crate::view::fmt_secs(secs))).small().color(DIM));
                    let s = if queued == 1 { "" } else { "s" };
                    ui.label(RichText::new(format!("⏳ {queued} message{s} not seen yet · enter to send now")).small().color(ACCENT));
                } else {
                    ui.label(RichText::new(format!("({} · ↓ {tokens} tokens · esc to interrupt)", crate::view::fmt_secs(secs))).small().color(DIM));
                }
            }
            Status::Starting => {
                ui.label(RichText::new("starting…").small().color(DIM));
            }
            Status::Exited => {
                ui.label(RichText::new("Claude stopped · Enter restarts it (resumes if it can) · /clear for a fresh one").small().color(RED));
            }
            Status::Idle => {}
        }
        if session.status != Status::Busy {
            if let Some((_, hook)) = session.hooks.last() {
                ui.label(RichText::new(format!("running {hook} hook…")).small().color(DIM));
            }
        }
        if !session.background.is_empty() {
            let first = &session.background[0];
            let secs = first.start.elapsed().map(|d| d.as_secs()).unwrap_or(0);
            let more = if session.background.len() > 1 { format!(" +{} more", session.background.len() - 1) } else { String::new() };
            let r = ui
                .add(egui::Label::new(RichText::new(format!("⧉ {} · {}{more}", crate::session::one_line(&first.desc, 60), crate::view::fmt_secs(secs))).small().color(Color32::from_rgb(0x8f, 0xb8, 0xff))).sense(Sense::click()))
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!("{}\n\nClick for live output (/tasks)", session.background.iter().map(|t| t.desc.as_str()).collect::<Vec<_>>().join("\n")));
            if r.clicked() {
                inp.tasks_panel = !inp.tasks_panel;
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
        if let Some((label, color)) = mode {
            ui.label(RichText::new(label).small().color(color));
            ui.label(RichText::new("(shift+tab to cycle)").small().color(DIM));
        }
        if inp.verbose {
            ui.label(RichText::new("verbose (ctrl+o)").small().color(DIM));
        }
        let used = ui.min_rect().right().max(left);
        let path = session.cwd.display().to_string();
        let galley = ui.painter().layout_no_wrap(path.clone(), egui::FontId::monospace(11.0), DIM);
        let w = galley.size().x;
        if right - w < used + 12.0 {
            return;
        }
        let path_rect = egui::Rect::from_min_size(egui::pos2(right - w, top + 2.0), vec2(w, 14.0));
        ui.painter().galley(path_rect.min, galley, DIM);
        ui.interact(path_rect, ui.scope_id().with("cwd"), Sense::hover()).on_hover_text(&path);
    });
}

fn help_panel(ui: &mut Ui) {
    let rows = [
        ("Enter / Shift+Enter, Ctrl+J", "send / newline"),
        ("Esc", "stop Claude; close panels and the side chat; clear the box; rewind the last prompt into it (asks first)"),
        ("/rewind", "pick any earlier prompt; ctrl+enter also restores files"),
        ("/btw [question]", "side chat that doesn't interrupt Claude; keep asking until you close it with esc"),
        ("/tasks", "background tasks with live output"),
        ("Shift+Tab", "cycle permission mode"),
        ("Alt+P", "switch model"),
        ("Ctrl+O", "verbose tool output"),
        ("Shift+Alt+Z", "maximise / restore pane"),
        ("Ctrl+Tab / Ctrl+Shift+Tab", "next / previous tab"),
        ("Ctrl+PgDn / Ctrl+PgUp", "next / previous tab"),
        ("Ctrl+1…8, Ctrl+9", "go to tab, last tab"),
        ("Ctrl+T", "new tab"),
        ("Alt+→ / Alt+←", "next / previous pane"),
        ("Alt+↑ / Alt+↓", "pane above / below"),
        ("Up / Down", "message history"),
        ("/  @  !", "commands, file mention, shell command"),
        ("/resume", "pick a past conversation"),
        ("Drop or Ctrl+V files, folders", "put their paths in the box; images are attached (hold Shift while dropping for the path)"),
        ("Drop a folder on the tab bar", "open it as a new tab"),
    ];
    Frame::new().fill(Color32::from_gray(0x18)).inner_margin(Margin::same(6)).corner_radius(4).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::Grid::new("help").num_columns(2).spacing([16.0, 2.0]).show(ui, |ui| {
            for (k, v) in rows {
                ui.label(RichText::new(k).monospace().small().color(Color32::from_rgb(0xb1, 0xb9, 0xf9)));
                ui.label(RichText::new(v).small().color(DIM));
                ui.end_row();
            }
        });
    });
}

fn model_picker(ui: &mut Ui, inp: &mut InputState, session: &mut Session) {
    let current = session.current_model_value();
    if inp.picker_sel.is_none() {
        inp.picker_sel = Some(session.models.iter().position(|m| Some(&m.value) == current.as_ref()).unwrap_or(0));
    }
    let n = session.models.len();
    let mut sel = inp.picker_sel.unwrap_or(0).min(n.saturating_sub(1));
    let mut chosen = None;
    let mut close = false;
    ui.input_mut(|i| {
        if i.consume_key(Modifiers::NONE, Key::ArrowDown) && n > 0 {
            sel = (sel + 1) % n;
        }
        if i.consume_key(Modifiers::NONE, Key::ArrowUp) && n > 0 {
            sel = (sel + n - 1) % n;
        }
        if i.consume_key(Modifiers::NONE, Key::Enter) && n > 0 {
            chosen = Some(sel);
        }
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            close = true;
        }
        let nums = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        for (k, key) in nums.iter().enumerate() {
            if k < n && i.consume_key(Modifiers::NONE, *key) {
                chosen = Some(k);
            }
        }
    });
    Frame::new()
        .fill(Color32::from_gray(0x18))
        .stroke(egui::Stroke::new(1.0, Color32::from_rgb(0x3b, 0x78, 0xff)))
        .inner_margin(Margin::same(8))
        .corner_radius(4)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(format!("Select model · current: {}", session.current_model_display())).strong());
            ui.label(RichText::new("↑↓ or number to pick · enter to confirm · esc to close").small().color(DIM));
            if session.models.is_empty() {
                ui.label(RichText::new("Model list not loaded yet").small().color(DIM));
            }
            for (k, m) in session.models.iter().enumerate() {
                let is_current = Some(&m.value) == current.as_ref();
                let row_h = 20.0;
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
                let resp = ui.interact(rect, ui.make_persistent_id(("model_row", k)), Sense::click());
                if resp.hovered() && mouse_moved(ui) {
                    sel = k;
                }
                if k == sel {
                    ui.painter().rect_filled(rect, 3, Color32::from_rgb(0x26, 0x3a, 0x5c));
                }
                let check = if is_current { "✔" } else { " " };
                let color = if k == sel { Color32::WHITE } else { Color32::from_gray(0xc8) };
                let text = format!("{} {}. {}", check, k + 1, m.display);
                let galley = ui.painter().layout_no_wrap(text, egui::FontId::monospace(13.5), color);
                let desc_x = rect.left() + 6.0 + galley.size().x + 14.0;
                ui.painter().galley(egui::pos2(rect.left() + 6.0, rect.center().y - galley.size().y / 2.0), galley, color);
                let desc = ui.painter().layout_no_wrap(m.description.clone(), egui::FontId::proportional(12.0), DIM);
                let clip = egui::Rect::from_min_max(egui::pos2(desc_x, rect.top()), rect.max);
                ui.painter().with_clip_rect(clip).galley(egui::pos2(desc_x, rect.center().y - desc.size().y / 2.0), desc, DIM);
                if resp.clicked_by(egui::PointerButton::Primary) {
                    chosen = Some(k);
                }
            }
        });
    inp.picker_sel = Some(sel);
    if let Some(k) = chosen {
        if let Some(m) = session.models.get(k).cloned() {
            session.set_model(&m.value);
        }
        close = true;
    }
    if close {
        inp.model_picker = false;
        inp.picker_sel = None;
    }
}

pub fn open_resume_picker(inp: &mut InputState, cwd: &Path, ctx: &egui::Context) {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    inp.resume_list = Some(slot.clone());
    inp.resume_filter.clear();
    inp.resume_sel = 0;
    let cwd = cwd.to_path_buf();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let list = list_sessions(&cwd, 80);
        *slot.lock().unwrap() = Some(list);
        ctx.request_repaint();
    });
}

pub fn ago(t: std::time::SystemTime) -> String {
    let secs = t.elapsed().map(|d| d.as_secs()).unwrap_or(0);
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86_399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

pub fn resume_picker(ui: &mut Ui, inp: &mut InputState, current: Option<&str>) -> Option<FooterAction> {
    let slot = inp.resume_list.clone()?;
    let guard = slot.lock().unwrap();
    let Some(all) = guard.as_ref() else {
        drop(guard);
        Frame::new().fill(Color32::from_gray(0x18)).inner_margin(Margin::same(8)).corner_radius(4).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Loading past conversations…").small().color(DIM));
        });
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            inp.resume_list = None;
        }
        return None;
    };
    let q = inp.resume_filter.to_lowercase();
    let shown: Vec<&PastSession> = all
        .iter()
        .filter(|s| q.is_empty() || s.title.to_lowercase().contains(&q) || s.prompt.to_lowercase().contains(&q) || s.id.starts_with(&q))
        .take(12)
        .collect();
    let n = shown.len();
    let mut sel = inp.resume_sel.min(n.saturating_sub(1));
    let mut chosen: Option<String> = None;
    let mut close = false;
    ui.input_mut(|i| {
        for e in &i.events {
            match e {
                egui::Event::Text(t) => inp.resume_filter.push_str(t),
                egui::Event::Key { key: Key::Backspace, pressed: true, .. } => {
                    inp.resume_filter.pop();
                }
                _ => {}
            }
        }
        i.events.retain(|e| !matches!(e, egui::Event::Text(_)));
        if i.consume_key(Modifiers::NONE, Key::ArrowDown) && n > 0 {
            sel = (sel + 1) % n;
        }
        if i.consume_key(Modifiers::NONE, Key::ArrowUp) && n > 0 {
            sel = (sel + n - 1) % n;
        }
        if i.consume_key(Modifiers::NONE, Key::Enter) && n > 0 {
            chosen = Some(shown[sel].id.clone());
        }
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            close = true;
        }
    });
    Frame::new()
        .fill(Color32::from_gray(0x18))
        .stroke(egui::Stroke::new(1.0, Color32::from_rgb(0x3b, 0x78, 0xff)))
        .inner_margin(Margin::same(8))
        .corner_radius(4)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Resume a conversation").strong());
            let filter = if inp.resume_filter.is_empty() { "type to search".to_string() } else { format!("search: {}", inp.resume_filter) };
            ui.label(RichText::new(format!("{filter} · ↑↓ · enter to resume · esc to close")).small().color(DIM));
            if n == 0 {
                ui.label(RichText::new("No matching conversations in this folder").small().color(DIM));
            }
            for (k, s) in shown.iter().enumerate() {
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                let resp = ui.interact(rect, ui.make_persistent_id(("resume_row", &s.id)), Sense::click());
                if resp.hovered() && mouse_moved(ui) {
                    sel = k;
                }
                if k == sel {
                    ui.painter().rect_filled(rect, 3, Color32::from_rgb(0x26, 0x3a, 0x5c));
                }
                let is_current = Some(s.id.as_str()) == current;
                let head = if s.title.is_empty() { s.prompt.clone() } else { s.title.clone() };
                let head = format!("{}{}", if is_current { "● " } else { "" }, head);
                let color = if k == sel { Color32::WHITE } else { Color32::from_gray(0xd0) };
                let p = ui.painter().with_clip_rect(rect);
                p.text(rect.left_top() + vec2(6.0, 2.0), egui::Align2::LEFT_TOP, head, egui::FontId::proportional(13.5), color);
                let sub = format!("{} · {} KB · {}", ago(s.modified), s.size / 1024, s.prompt.chars().take(140).collect::<String>());
                p.text(rect.left_top() + vec2(6.0, 18.0), egui::Align2::LEFT_TOP, sub, egui::FontId::proportional(11.5), DIM);
                if resp.clicked_by(egui::PointerButton::Primary) {
                    chosen = Some(s.id.clone());
                }
            }
        });
    drop(guard);
    inp.resume_sel = sel;
    if close {
        inp.resume_list = None;
        return None;
    }
    let id = chosen?;
    inp.resume_list = None;
    Some(FooterAction::ResumeId(id))
}

fn card_frame(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .stroke(egui::Stroke::new(1.0, Color32::from_rgb(0x3b, 0x78, 0xff)))
        .inner_margin(Margin::same(8))
        .corner_radius(4)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().color(Color32::from_rgb(0xb1, 0xb9, 0xf9)));
            add(ui);
        });
}

fn option_row(ui: &mut Ui, n: usize, selected: bool, label: &str, desc: &str) -> bool {
    let arrow = if selected { "❯" } else { " " };
    let color = if selected { Color32::from_rgb(0xb1, 0xb9, 0xf9) } else { Color32::from_gray(0xcc) };
    let r = ui.add(egui::Label::new(RichText::new(format!("{arrow} {n}. {label}")).monospace().color(color)).sense(Sense::click()));
    if r.hovered() && mouse_moved(ui) && !selected {
        ui.data_mut(|d| d.insert_temp(egui::Id::NULL.with("card_hover"), n - 1));
    }
    if !desc.is_empty() {
        ui.label(RichText::new(format!("     {desc}")).small().color(DIM));
    }
    r.clicked()
}

struct Keys {
    num: Option<usize>,
    up: bool,
    down: bool,
    enter: bool,
    space: bool,
    esc: bool,
}

fn card_keys(ui: &mut Ui, enabled: bool, text_focused: bool) -> Keys {
    let mut k = Keys { num: None, up: false, down: false, enter: false, space: false, esc: false };
    if !enabled {
        return k;
    }
    ui.input_mut(|i| {
        k.esc = i.consume_key(Modifiers::NONE, Key::Escape);
        k.enter = i.consume_key(Modifiers::NONE, Key::Enter);
        // The card's text boxes are single-line, so Up/Down keep moving between options even
        // while typing in one.
        k.up = i.consume_key(Modifiers::NONE, Key::ArrowUp);
        k.down = i.consume_key(Modifiers::NONE, Key::ArrowDown);
        if text_focused {
            return;
        }
        k.space = i.consume_key(Modifiers::NONE, Key::Space);
        let nums = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        for (n, key) in nums.iter().enumerate() {
            if i.consume_key(Modifiers::NONE, *key) {
                k.num = Some(n);
            }
        }
    });
    k
}

fn permission_card(ui: &mut Ui, inp: &mut InputState, session: &mut Session, md: &mut CommonMarkCache, focused: bool) {
    let req = session.pending.front().expect("pending checked");
    match req.tool_name.as_str() {
        "AskUserQuestion" => question_card(ui, inp, session, focused),
        "ExitPlanMode" => plan_card(ui, inp, session, md, focused),
        _ => tool_card(ui, inp, session, md, focused),
    }
}

/// Landing on a card's free-text option focuses its box so typing goes straight in; leaving it
/// hands focus back so number keys and Space pick options again.
fn sync_text_focus(ui: &mut Ui, prev_sel: usize, sel: usize, text_idx: usize, text_id: egui::Id) {
    if sel == prev_sel {
        return;
    }
    if sel == text_idx {
        ui.memory_mut(|m| m.request_focus(text_id));
        ui.ctx().request_repaint();
    } else if ui.memory(|m| m.has_focus(text_id)) {
        ui.memory_mut(|m| m.surrender_focus(text_id));
    }
}

fn text_box(ui: &mut Ui, text: &mut String, hint: &str, id: egui::Id) -> bool {
    let r = ui.add(
        egui::TextEdit::singleline(text)
            .id(id)
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .font(egui::TextStyle::Monospace),
    );
    r.has_focus()
}

fn tool_card(ui: &mut Ui, inp: &mut InputState, session: &mut Session, md: &mut CommonMarkCache, focused: bool) {
    let req: &PermissionRequest = session.pending.front().unwrap();
    let can_always = req.suggestions.as_array().is_some_and(|a| !a.is_empty());
    let options: Vec<&str> = if can_always {
        vec!["Yes", "Yes, and don't ask again for this", "No, and tell Claude what to do differently"]
    } else {
        vec!["Yes", "No, and tell Claude what to do differently"]
    };
    let deny_idx = options.len() - 1;
    let text_id = ui.make_persistent_id(("deny", &req.request_id));
    let text_focused = ui.memory(|m| m.has_focus(text_id));
    let keys = card_keys(ui, focused, text_focused);
    let prev_sel = inp.card_sel;
    let title = format!("{}({})", req.tool_name, view::tool_summary(&req.tool_name, &req.input));
    let input = req.input.clone();
    let tool = req.tool_name.clone();
    let mut pick = keys.num.filter(|n| *n < options.len());
    card_frame(ui, &title, |ui| {
        egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| match tool.as_str() {
            "Bash" | "PowerShell" => {
                let fence = if tool == "PowerShell" { "powershell" } else { "bash" };
                CommonMarkViewer::new().show(ui, md, &format!("```{fence}\n{}\n```", input.get("command").and_then(Value::as_str).unwrap_or_default()));
                if let Some(d) = input.get("description").and_then(Value::as_str) {
                    ui.label(RichText::new(d).small().color(DIM));
                }
            }
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
                let body = input
                    .get("new_string")
                    .or_else(|| input.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let lang = input.get("file_path").or_else(|| input.get("notebook_path")).and_then(Value::as_str).and_then(egui_commonmark_backend::highlight::lang_for_path);
                CommonMarkViewer::new().show(ui, md, &format!("```{}\n{}\n```", lang.unwrap_or_default(), body.chars().take(4000).collect::<String>()));
            }
            _ => {
                CommonMarkViewer::new().show(ui, md, &format!("```json\n{}\n```", serde_json::to_string_pretty(&input).unwrap_or_default()));
            }
        });
        ui.label(RichText::new("Do you want to proceed?").strong());
        for (n, o) in options.iter().enumerate() {
            if option_row(ui, n + 1, inp.card_sel == n, o, "") {
                pick = Some(n);
            }
        }
        if inp.card_sel == deny_idx {
            text_box(ui, &mut inp.card_text, "tell Claude what to do instead (Enter to send)", text_id);
        }
    });
    if let Some(h) = ui.data_mut(|d| d.remove_temp::<usize>(egui::Id::NULL.with("card_hover"))) {
        inp.card_sel = h;
    }
    if keys.up {
        inp.card_sel = inp.card_sel.saturating_sub(1);
    }
    if keys.down {
        inp.card_sel = (inp.card_sel + 1).min(deny_idx);
    }
    sync_text_focus(ui, prev_sel, inp.card_sel, deny_idx, text_id);
    if let Some(n) = pick {
        inp.card_sel = n;
        if n == deny_idx {
            ui.memory_mut(|m| m.request_focus(text_id));
            return;
        }
    }
    let commit = if keys.esc { Some(deny_idx) } else if keys.enter || pick.is_some() { Some(inp.card_sel) } else { None };
    let Some(choice) = commit else { return };
    if choice == deny_idx {
        let msg = if inp.card_text.trim().is_empty() {
            "The user doesn't want to proceed with this tool use. STOP what you are doing and wait for the user to tell you how to proceed.".to_string()
        } else {
            format!("The user doesn't want to proceed with this tool use. They said: {}", inp.card_text.trim())
        };
        session.answer_permission(false, None, false, &msg);
    } else {
        session.answer_permission(true, None, choice == 1 && can_always, "");
    }
    inp.card_sel = 0;
    inp.card_text.clear();
}

fn plan_card(ui: &mut Ui, inp: &mut InputState, session: &mut Session, md: &mut CommonMarkCache, focused: bool) {
    let req = session.pending.front().unwrap();
    let plan = req.input.get("plan").and_then(Value::as_str).unwrap_or_default().to_string();
    let text_id = ui.make_persistent_id(("plan", &req.request_id));
    let text_focused = ui.memory(|m| m.has_focus(text_id));
    let keys = card_keys(ui, focused, text_focused);
    let prev_sel = inp.card_sel;
    let options = ["Yes, and auto-accept edits", "Yes, and manually approve edits", "No, keep planning"];
    let mut pick = keys.num.filter(|n| *n < options.len());
    card_frame(ui, "Ready to code? Here is Claude's plan:", |ui| {
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            CommonMarkViewer::new().show(ui, md, &plan);
        });
        for (n, o) in options.iter().enumerate() {
            if option_row(ui, n + 1, inp.card_sel == n, o, "") {
                pick = Some(n);
            }
        }
        if inp.card_sel == 2 {
            text_box(ui, &mut inp.card_text, "tell Claude what to change", text_id);
        }
    });
    if let Some(h) = ui.data_mut(|d| d.remove_temp::<usize>(egui::Id::NULL.with("card_hover"))) {
        inp.card_sel = h;
    }
    if keys.up {
        inp.card_sel = inp.card_sel.saturating_sub(1);
    }
    if keys.down {
        inp.card_sel = (inp.card_sel + 1).min(2);
    }
    sync_text_focus(ui, prev_sel, inp.card_sel, 2, text_id);
    if pick == Some(2) {
        inp.card_sel = 2;
        ui.memory_mut(|m| m.request_focus(text_id));
        return;
    }
    if let Some(n) = pick {
        inp.card_sel = n;
    }
    let commit = if keys.esc { Some(2) } else if keys.enter || pick.is_some() { Some(inp.card_sel) } else { None };
    let Some(choice) = commit else { return };
    match choice {
        0 => {
            session.answer_permission(true, None, false, "");
            session.set_permission_mode("acceptEdits");
        }
        1 => {
            session.answer_permission(true, None, false, "");
            session.set_permission_mode("default");
        }
        _ => {
            let msg = if inp.card_text.trim().is_empty() {
                "The user wants to keep planning.".to_string()
            } else {
                format!("The user wants to keep planning. Feedback: {}", inp.card_text.trim())
            };
            session.answer_permission(false, None, false, &msg);
        }
    }
    inp.card_sel = 0;
    inp.card_text.clear();
}

fn question_card(ui: &mut Ui, inp: &mut InputState, session: &mut Session, focused: bool) {
    let req = session.pending.front().unwrap();
    let questions: Vec<Value> = req.input.get("questions").and_then(Value::as_array).cloned().unwrap_or_default();
    if questions.is_empty() {
        session.answer_permission(true, None, false, "");
        return;
    }
    if inp.q_answers.len() != questions.len() {
        inp.q_answers = vec![Vec::new(); questions.len()];
        inp.q_other = vec![String::new(); questions.len()];
        inp.q_index = 0;
        inp.card_sel = 0;
    }
    let qi = inp.q_index.min(questions.len() - 1);
    let q = &questions[qi];
    let question = q.get("question").and_then(Value::as_str).unwrap_or_default().to_string();
    let header = q.get("header").and_then(Value::as_str).unwrap_or("Question").to_string();
    let multi = q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false);
    let opts: Vec<(String, String)> = q
        .get("options")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|o| {
                    (
                        o.get("label").and_then(Value::as_str).unwrap_or_default().to_string(),
                        o.get("description").and_then(Value::as_str).unwrap_or_default().to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let other_idx = opts.len();
    let text_id = ui.make_persistent_id(("other", &req.request_id, qi));
    let text_focused = ui.memory(|m| m.has_focus(text_id));
    let keys = card_keys(ui, focused, text_focused);
    let prev_sel = inp.card_sel;
    let mut pick = keys.num.filter(|n| *n <= other_idx);
    let progress = if questions.len() > 1 { format!("  ({}/{})", qi + 1, questions.len()) } else { String::new() };
    card_frame(ui, &format!("☐ {header}{progress}"), |ui| {
        ui.add(egui::Label::new(RichText::new(&question).strong()).wrap());
        for (n, (label, desc)) in opts.iter().enumerate() {
            let mark = if multi { if inp.q_answers[qi].contains(&n) { "[✔] " } else { "[ ] " } } else { "" };
            if option_row(ui, n + 1, inp.card_sel == n, &format!("{mark}{label}"), desc) {
                pick = Some(n);
            }
        }
        if option_row(ui, other_idx + 1, inp.card_sel == other_idx, "Type something else", "") {
            pick = Some(other_idx);
        }
        if inp.card_sel == other_idx {
            text_box(ui, &mut inp.q_other[qi], "your answer", text_id);
        }
        let hint = if multi { "space/click to toggle · enter to continue · esc to cancel" } else { "enter to select · esc to cancel" };
        ui.label(RichText::new(hint).small().color(DIM));
    });
    if let Some(h) = ui.data_mut(|d| d.remove_temp::<usize>(egui::Id::NULL.with("card_hover"))) {
        inp.card_sel = h;
    }
    if keys.up {
        inp.card_sel = inp.card_sel.saturating_sub(1);
    }
    if keys.down {
        inp.card_sel = (inp.card_sel + 1).min(other_idx);
    }
    sync_text_focus(ui, prev_sel, inp.card_sel, other_idx, text_id);
    if keys.esc {
        session.answer_permission(false, None, false, "The user declined to answer the question.");
        inp.q_answers.clear();
        inp.card_sel = 0;
        return;
    }
    if let Some(n) = pick {
        inp.card_sel = n;
        if n == other_idx {
            ui.memory_mut(|m| m.request_focus(text_id));
            return;
        }
        if multi {
            let a = &mut inp.q_answers[qi];
            if let Some(p) = a.iter().position(|x| *x == n) {
                a.remove(p);
            } else {
                a.push(n);
            }
            return;
        }
        inp.q_answers[qi] = vec![n];
        inp.q_other[qi].clear();
    } else if keys.space && multi && inp.card_sel < other_idx {
        let n = inp.card_sel;
        let a = &mut inp.q_answers[qi];
        if let Some(p) = a.iter().position(|x| *x == n) {
            a.remove(p);
        } else {
            a.push(n);
        }
        return;
    } else if keys.enter && !multi && inp.card_sel < other_idx {
        inp.q_answers[qi] = vec![inp.card_sel];
        inp.q_other[qi].clear();
    } else if keys.enter && !multi && inp.card_sel == other_idx {
        // Enter in the "type something else" box sends the typed answer in place of any option.
        if inp.q_other[qi].trim().is_empty() {
            return;
        }
        inp.q_answers[qi].clear();
    } else if !keys.enter {
        return;
    }

    if qi + 1 < questions.len() {
        inp.q_index = qi + 1;
        inp.card_sel = 0;
        return;
    }
    let mut answers = serde_json::Map::new();
    for (k, q) in questions.iter().enumerate() {
        let question = q.get("question").and_then(Value::as_str).unwrap_or_default();
        let labels: Vec<String> = q
            .get("options")
            .and_then(Value::as_array)
            .map(|a| inp.q_answers[k].iter().filter_map(|&n| a.get(n)?.get("label")?.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let mut parts = labels;
        if !inp.q_other[k].trim().is_empty() {
            parts.push(inp.q_other[k].trim().to_string());
        }
        answers.insert(question.to_string(), json!(parts.join(", ")));
    }
    let mut input = session.pending.front().unwrap().input.clone();
    input["answers"] = Value::Object(answers);
    session.answer_permission(true, Some(input), false, "");
    inp.q_answers.clear();
    inp.card_sel = 0;
}
