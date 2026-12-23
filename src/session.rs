use base64::Engine;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const VISIBLE_REPAINT: Duration = Duration::from_millis(33);
const HIDDEN_REPAINT: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub struct Img {
    pub uri: String,
    pub bytes: egui::load::Bytes,
    /// Set when this is a video's poster frame; clicking plays the file instead of zooming.
    pub video: Option<PathBuf>,
    /// The file on disk this came from, when there is one (enables copy-file / open-location).
    pub path: Option<PathBuf>,
}

impl Img {
    pub fn from_bytes(bytes: Vec<u8>, ext: &str) -> Self {
        Self {
            uri: format!("bytes://{}.{}", uuid::Uuid::new_v4(), ext),
            bytes: egui::load::Bytes::from(bytes),
            video: None,
            path: None,
        }
    }

    /// Loads an image file, or a poster frame for a video file.
    pub fn from_path(path: &Path) -> Option<Self> {
        if is_video(path) {
            let png = crate::media::video_thumbnail(path).unwrap_or_else(crate::media::placeholder);
            return Some(Self { video: Some(path.to_path_buf()), path: Some(path.to_path_buf()), ..Self::from_bytes(png, "png") });
        }
        let media = media_for_path(path)?;
        let bytes = std::fs::read(path).ok().filter(|b| b.len() < 30_000_000)?;
        Some(Self { path: Some(path.to_path_buf()), ..Self::from_bytes(bytes, ext_for_media(media)) })
    }

    pub fn from_base64(data: &str, media_type: &str) -> Option<Self> {
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
        Some(Self::from_bytes(bytes, ext_for_media(media_type)))
    }
}

pub fn ext_for_media(media_type: &str) -> &'static str {
    match media_type {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    }
}

const VIDEO_EXTS: [&str; 8] = ["mp4", "m4v", "mov", "webm", "mkv", "avi", "wmv", "mpg"];

pub fn is_video(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| VIDEO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

pub fn media_for_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

pub struct ToolResult {
    pub text: String,
    pub images: Vec<Img>,
    pub is_error: bool,
    /// The CLI's structured `tool_use_result` (diff hunks, line and file counts), with bulky
    /// copies of file contents removed. `Null` when the CLI sent none.
    pub meta: Value,
}

/// Appended to Claude Code's system prompt. Any `--append-system-prompt` also switches headless
/// mode's identity line from "a Claude agent built on the Agent SDK" back to "Claude Code".
const GRID_PROMPT: &str = "You are running inside Claude Grid, a desktop app that shows several Claude Code sessions side by side. \
It renders Read, Edit and Write tool calls as file summaries and diffs, so prefer those tools over cat, sed or heredocs for reading \
and editing files, even when permissions are bypassed. If you need the user to run a shell command themselves (e.g., an interactive \
login like `gcloud auth login`), suggest they type `! <command>` in the prompt; the `!` prefix runs the command in this session so its \
output lands directly in the conversation.";

/// Drops the copies of whole files the CLI includes in some results; nothing renders them.
fn slim_meta(mut meta: Value) -> Value {
    if let Some(obj) = meta.as_object_mut() {
        // The result text and the call's input already hold these.
        for k in ["originalFile", "oldString", "newString", "stdout", "stderr", "filenames"] {
            obj.remove(k);
        }
        if let Some(file) = obj.get_mut("file").and_then(Value::as_object_mut) {
            file.remove("content");
            file.remove("base64");
        }
        if obj.get("type").and_then(Value::as_str) != Some("create") {
            obj.remove("content");
        } else if let Some(Value::String(c)) = obj.get_mut("content") {
            *c = cap_result_text(std::mem::take(c));
        }
    }
    meta
}

pub enum Entry {
    User { text: String, images: Vec<Img> },
    Text { text: String, files: Vec<(PathBuf, Img)> },
    Thinking(String),
    Tool { id: String, name: String, input: Value, result: Option<ToolResult>, children: Vec<SubStep> },
    Bash { command: String, output: String },
    Info(String),
    Error(String),
    Done { duration_ms: u64, turns: u64, at: std::time::SystemTime },
}

pub struct SubStep {
    pub name: String,
    pub input: Value,
}

#[derive(Clone)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    pub hint: String,
}

#[derive(Clone)]
pub struct ModelInfo {
    pub value: String,
    pub resolved: String,
    pub display: String,
    pub description: String,
}

#[derive(Clone)]
pub struct McpServer {
    pub name: String,
    pub status: String,
}

pub struct BgTask {
    pub id: String,
    pub desc: String,
    pub start: std::time::SystemTime,
}

/// An open /btw conversation. Each question carries the answered ones before it as history.
#[derive(Default)]
pub struct SideChat {
    pub questions: Vec<SideQuestion>,
    /// Draft in the side chat's own box.
    pub text: String,
    /// Bring the newest question to the top of the card on the next draw.
    pub scroll: bool,
}

impl SideChat {
    pub fn waiting(&self) -> bool {
        self.questions.iter().any(|q| q.answer.is_none())
    }
}

pub struct SideQuestion {
    id: u64,
    pub question: String,
    pub answer: Option<String>,
    pub failed: bool,
}

pub struct PromptMark {
    pub pos: usize,
    pub text: String,
}

pub struct PermissionRequest {
    pub request_id: String,
    pub tool_name: String,
    pub input: Value,
    pub suggestions: Value,
    pub tool_use_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Starting,
    Idle,
    Busy,
    Exited,
}

enum Incoming {
    Line(String),
    Stderr(String),
    Bash(String, String),
    History(Vec<Value>),
    Exited,
}

pub struct Session {
    pub entries: Vec<Entry>,
    pub status: Status,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub live_text: String,
    pub busy_since: Option<Instant>,
    pub cwd: PathBuf,
    pub unseen: bool,
    pub commands: Vec<CommandInfo>,
    pub models: Vec<ModelInfo>,
    pub agents: Vec<String>,
    pub mcp_servers: Vec<McpServer>,
    pub terminal_only: Vec<String>,
    pub model_choice: Option<String>,
    pub activity: Option<String>,
    pub remote_url: Option<String>,
    pub title: Option<String>,
    pub permission_mode: String,
    pub pending: VecDeque<PermissionRequest>,
    pub out_tokens: usize,
    pub bash_context: Vec<String>,
    /// "API error · retrying in 5s (attempt 2/10)" while the CLI retries a failed request.
    pub retry: Option<String>,
    /// Recent stderr lines, shown only if the CLI exits; while it runs they are just logged.
    stderr_tail: VecDeque<String>,
    /// The last usage-limit status reported, so each warning shows once.
    rate_status: Option<String>,
    tx: Sender<Incoming>,
    ctx: egui::Context,
    tool_index: HashMap<String, usize>,
    pub tool_started: HashMap<String, Instant>,
    pub background: Vec<BgTask>,
    pub task_output: HashMap<String, String>,
    pub side: Option<SideChat>,
    side_seq: u64,
    pub tool_summaries: HashMap<String, String>,
    pub subagent_progress: HashMap<String, (String, u64)>,
    pub hooks: Vec<(String, String)>,
    pub tool_took: HashMap<String, std::time::Duration>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: Receiver<Incoming>,
    pub rev: u64,
    pub suggestion: Option<String>,
    pub sends: u64,
    pub loading_history: bool,
    user_marks: Vec<(usize, String)>,
    queued: std::collections::HashSet<String>,
    /// When each queued prompt was picked up by Claude, for a brief "seen" flash.
    picked_up: HashMap<String, Instant>,
    /// Whether this CLI reports `command_lifecycle`; without it a prompt can't be tracked once queued.
    lifecycle_seen: bool,
    /// Set from the transcript's right-click menu: interrupt so the queued prompts run now.
    pub send_now: std::cell::Cell<bool>,
    /// Set from the "Interrupted" line's Continue button: resume the stopped turn.
    pub continue_now: std::cell::Cell<bool>,
    discard_turn: bool,
    interrupted: bool,
    pending_rewind: Option<(String, bool)>,
    visible: Arc<AtomicBool>,
    /// `!` shell commands still running; their output goes into the next prompt's context.
    bash_running: usize,
    /// Show the "── resumed ──" marker after loaded history (off when a self-update resumes).
    pub resume_marker: bool,
    /// Appended after resumed history, e.g. the last "Done" line carried over a self-update.
    pub restore_tail: Vec<Entry>,
}

impl Session {
    pub fn spawn(
        cwd: &Path,
        resume: Option<&str>,
        extra_args: &[String],
        env: &[(String, String)],
        ctx: &egui::Context,
    ) -> Self {
        let (tx, rx) = channel();
        let mut session = Self {
            entries: Vec::new(),
            status: Status::Starting,
            session_id: resume.map(str::to_string),
            model: None,
            live_text: String::new(),
            busy_since: None,
            cwd: cwd.to_path_buf(),
            unseen: false,
            commands: Vec::new(),
            models: Vec::new(),
            agents: Vec::new(),
            mcp_servers: Vec::new(),
            terminal_only: Vec::new(),
            model_choice: None,
            activity: None,
            remote_url: None,
            title: None,
            permission_mode: "default".into(),
            pending: VecDeque::new(),
            out_tokens: 0,
            bash_context: Vec::new(),
            retry: None,
            stderr_tail: VecDeque::new(),
            rate_status: None,
            tx: tx.clone(),
            ctx: ctx.clone(),
            tool_index: HashMap::new(),
            tool_started: HashMap::new(),
            background: Vec::new(),
            task_output: HashMap::new(),
            side: None,
            side_seq: 0,
            tool_summaries: HashMap::new(),
            subagent_progress: HashMap::new(),
            hooks: Vec::new(),
            tool_took: HashMap::new(),
            child: None,
            stdin: None,
            rx,
            rev: 0,
            suggestion: None,
            sends: 0,
            loading_history: false,
            user_marks: Vec::new(),
            queued: std::collections::HashSet::new(),
            picked_up: HashMap::new(),
            lifecycle_seen: false,
            send_now: std::cell::Cell::new(false),
            continue_now: std::cell::Cell::new(false),
            discard_turn: false,
            interrupted: false,
            pending_rewind: None,
            visible: Arc::new(AtomicBool::new(true)),
            bash_running: 0,
            resume_marker: true,
            restore_tail: Vec::new(),
        };

        if let Some(id) = resume {
            session.loading_history = true;
            spawn_history_reader(id.to_string(), tx.clone(), ctx.clone());
        }

        let mut cmd = Command::new("claude");
        cmd.args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--prompt-suggestions",
        ]);
        // Headless (-p) sessions leave Claude in Chrome off unless asked for, unlike the TUI.
        if !extra_args.iter().any(|a| a == "--chrome" || a == "--no-chrome") {
            cmd.arg("--chrome");
        }
        cmd.args(extra_args);
        if !extra_args.iter().any(|a| a == "--append-system-prompt" || a == "--system-prompt") {
            cmd.args(["--append-system-prompt", GRID_PROMPT]);
        }
        if let Some(id) = resume {
            cmd.args(["--resume", id]);
        }
        cmd.envs(env.iter().map(|(k, v)| (k, v)));
        cmd.env("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "1");
        cmd.current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                log!("session: could not start claude in {cwd:?}: {e}");
                session.entries.push(Entry::Error(format!("Could not start `claude`: {e}")));
                session.status = Status::Exited;
                return session;
            }
        };

        log!("session: started claude pid {} in {cwd:?} resume={resume:?}", child.id());
        #[cfg(windows)]
        close_with_app(&child);
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        session.stdin = child.stdin.take();
        session.child = Some(child);

        spawn_reader(stdout, tx.clone(), ctx.clone(), session.visible.clone(), Incoming::Line);
        spawn_reader(stderr, tx.clone(), ctx.clone(), session.visible.clone(), Incoming::Stderr);
        session.status = Status::Idle;
        session.write_line(&json!({"type": "control_request", "request_id": "init", "request": {"subtype": "initialize", "promptSuggestions": true}}));
        session.set_remote(true);
        session
    }

    fn apply_history(&mut self, lines: Vec<Value>) {
        self.loading_history = false;
        if lines.is_empty() {
            self.entries.append(&mut self.restore_tail);
            return;
        }
        let live = std::mem::take(&mut self.entries);
        let live_index = std::mem::take(&mut self.tool_index);
        let live_marks = std::mem::take(&mut self.user_marks);
        for v in &lines {
            match v.get("type").and_then(Value::as_str) {
                Some("user") => self.on_user(v, true),
                Some("assistant") => self.on_assistant(v, true),
                _ => {}
            }
        }
        self.entries.append(&mut self.restore_tail);
        if self.resume_marker {
            self.entries.push(Entry::Info("── resumed ──".into()));
        }
        let offset = self.entries.len();
        self.tool_index.extend(live_index.into_iter().map(|(id, i)| (id, i + offset)));
        self.user_marks.extend(live_marks.into_iter().map(|(i, id)| (i + offset, id)));
        self.entries.extend(live);
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.rx.try_recv() {
            changed = true;
            match msg {
                Incoming::Line(line) => self.on_line(&line),
                Incoming::Stderr(line) => {
                    // Like the terminal UI, keep CLI diagnostics out of the transcript; they only
                    // matter if the CLI dies, when the tail is shown with the exit code.
                    if !line.trim().is_empty() && !line.trim_start().starts_with("[bridge]") {
                        log!("session stderr: {line}");
                        if self.stderr_tail.len() == 20 {
                            self.stderr_tail.pop_front();
                        }
                        self.stderr_tail.push_back(line);
                    }
                }
                Incoming::Bash(command, output) => {
                    self.bash_running = self.bash_running.saturating_sub(1);
                    self.bash_context.push(format!(
                        "<bash-input>{command}</bash-input>\n<bash-stdout>{output}</bash-stdout>"
                    ));
                    self.entries.push(Entry::Bash { command, output });
                }
                Incoming::History(lines) => self.apply_history(lines),
                Incoming::Exited => {}
            }
        }
        if self.status != Status::Exited {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(code)) = child.try_wait() {
                    log!("session: claude pid {} exited ({code})", child.id());
                    self.status = Status::Exited;
                    self.busy_since = None;
                    self.retry = None;
                    if !code.success() && !self.stderr_tail.is_empty() {
                        let tail: Vec<String> = self.stderr_tail.drain(..).collect();
                        self.entries.push(Entry::Error(tail.join("\n")));
                    }
                    self.entries.push(Entry::Info(format!("Claude exited ({code})")));
                    changed = true;
                }
            }
        }
        if changed {
            self.rev += 1;
        }
        changed
    }

    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Relaxed);
    }

    fn on_line(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            if !line.trim().is_empty() {
                self.entries.push(Entry::Info(line.to_string()));
            }
            return;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("control_request") => return self.on_control_request(&v),
            Some("control_response") => return self.on_control_response(&v),
            Some("control_cancel_request") => {
                let id = v.get("request_id").and_then(Value::as_str).unwrap_or_default();
                self.pending.retain(|p| p.request_id != id);
                return;
            }
            _ => {}
        }
        if let Some(parent) = v.get("parent_tool_use_id").and_then(Value::as_str) {
            self.on_subagent(parent, &v);
            return;
        }
        if let Some(id) = v.get("session_id").and_then(Value::as_str) {
            self.session_id = Some(id.to_string());
        }
        match v.get("type").and_then(Value::as_str) {
            Some("system") => {
                match v.get("subtype").and_then(Value::as_str) {
                    Some("init") => {
                        self.model = v.get("model").and_then(Value::as_str).map(str::to_string);
                        if let Some(m) = v.get("permissionMode").and_then(Value::as_str) {
                            self.permission_mode = m.to_string();
                        }
                        if let Some(list) = v.get("mcp_servers").and_then(Value::as_array) {
                            self.mcp_servers = list
                                .iter()
                                .map(|m| McpServer {
                                    name: m.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                                    status: m.get("status").and_then(Value::as_str).unwrap_or_default().to_string(),
                                })
                                .collect();
                        }
                        if let Some(list) = v.get("terminal_slash_commands").and_then(Value::as_array) {
                            self.terminal_only = list.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
                        }
                        if let Some(a) = v.get("agents").and_then(Value::as_array) {
                            self.agents = a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
                        }
                        if self.commands.is_empty() {
                            if let Some(c) = v.get("slash_commands").and_then(Value::as_array) {
                                self.commands = c
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(|n| CommandInfo { name: n.to_string(), description: String::new(), hint: String::new() })
                                    .collect();
                            }
                        }
                    }
                    Some("status") => {
                        self.activity = v.get("status").and_then(Value::as_str).map(str::to_string);
                        if let Some(err) = v.get("compact_error").and_then(Value::as_str) {
                            self.entries.push(Entry::Info(format!("Compact failed: {err}")));
                        }
                    }
                    Some("session_title_changed") => {
                        self.title = v.get("title").and_then(Value::as_str).map(str::to_string);
                    }
                    Some("background_tasks_changed") => {
                        self.background = v
                            .get("tasks")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .map(|t| BgTask {
                                        id: t.get("task_id").and_then(Value::as_str).unwrap_or_default().to_string(),
                                        // Without a description the CLI sends the whole command, which can be a long script.
                                        desc: one_line(t.get("description").and_then(Value::as_str).unwrap_or("task"), 200),
                                        start: std::time::UNIX_EPOCH
                                            + std::time::Duration::from_millis(t.get("start_time").and_then(Value::as_u64).unwrap_or(0)),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                    }
                    Some("hook_started") => {
                        let id = v.get("hook_id").and_then(Value::as_str).unwrap_or_default().to_string();
                        let name = v.get("hook_name").and_then(Value::as_str).unwrap_or("hook").to_string();
                        self.hooks.push((id, name));
                    }
                    Some("hook_response") => {
                        let id = v.get("hook_id").and_then(Value::as_str).unwrap_or_default();
                        self.hooks.retain(|(h, _)| h != id);
                        self.on_hook_response(&v);
                    }
                    Some("api_retry") => {
                        let attempt = v.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                        let max = v.get("max_retries").and_then(Value::as_u64).unwrap_or(0);
                        let secs = v.get("retry_delay_ms").and_then(Value::as_u64).unwrap_or(0).div_ceil(1000);
                        let status = v.get("error_status").and_then(Value::as_u64).map(|s| format!(" {s}")).unwrap_or_default();
                        self.retry = Some(format!("API error{status} · retrying in {secs}s (attempt {attempt}/{max})"));
                    }
                    Some("task_notification") => {
                        let id = v.get("task_id").and_then(Value::as_str).unwrap_or_default();
                        let summary = v.get("summary").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_string)
                            .or_else(|| self.background.iter().find(|t| t.id == id).map(|t| t.desc.clone()))
                            .unwrap_or_else(|| "Background task".into());
                        let status = v.get("status").and_then(Value::as_str).unwrap_or("finished");
                        let line = task_note(&summary, status);
                        self.entries.push(if status == "failed" { Entry::Error(line) } else { Entry::Info(line) });
                    }
                    Some("local_command_output") => {
                        if let Some(t) = system_text(&v) {
                            self.entries.push(Entry::Text { text: t, files: Vec::new() });
                        }
                    }
                    Some("informational" | "model_fallback" | "model_refusal_fallback" | "model_consent_fallback" | "model_refusal_no_fallback") => {
                        if let Some(t) = system_text(&v) {
                            self.entries.push(Entry::Info(t));
                        }
                    }
                    Some("compact_boundary") => self.entries.push(Entry::Info("── conversation compacted ──".into())),
                    _ => {}
                }
            }
            Some("rate_limit_event") => self.on_rate_limit(&v),
            Some("tool_progress") => {
                if let Some(parent) = v.get("parent_tool_use_id").and_then(Value::as_str) {
                    let name = v.get("tool_name").and_then(Value::as_str).unwrap_or("tool").to_string();
                    let secs = v.get("elapsed_time_seconds").and_then(Value::as_f64).unwrap_or(0.0) as u64;
                    self.subagent_progress.insert(parent.to_string(), (name, secs));
                }
            }
            Some("tool_use_summary") => {
                let summary = v.get("summary").and_then(Value::as_str).unwrap_or_default().to_string();
                for id in v.get("preceding_tool_use_ids").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                    self.tool_summaries.insert(id.to_string(), summary.clone());
                }
            }
            Some("command_lifecycle") => {
                let id = v.get("command_uuid").and_then(Value::as_str).unwrap_or_default().to_string();
                self.lifecycle_seen = true;
                match v.get("state").and_then(Value::as_str) {
                    Some("queued") => {
                        self.queued.insert(id);
                    }
                    Some("started") => {
                        if self.queued.remove(&id) {
                            self.picked_up.insert(id, Instant::now());
                        }
                        self.mark_remote_turn();
                    }
                    _ => {
                        if self.queued.remove(&id) {
                            self.picked_up.insert(id, Instant::now());
                        }
                    }
                }
            }
            Some("result") if self.discard_turn => {
                self.discard_turn = false;
                self.live_text.clear();
                self.status = Status::Idle;
                self.busy_since = None;
                self.send_pending_rewind();
            }
            Some("stream_event" | "assistant" | "user" | "prompt_suggestion") if self.discard_turn => {}
            Some("stream_event") => {
                self.retry = None;
                self.mark_remote_turn();
                self.on_stream_event(&v["event"]);
            }
            Some("prompt_suggestion") => {
                self.suggestion = v.get("suggestion").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
            }
            Some("assistant") => {
                self.suggestion = None;
                self.mark_remote_turn();
                self.live_text.clear();
                self.on_assistant(&v, false);
            }
            Some("user") => self.on_user(&v, false),
            Some("result") => {
                if !self.lifecycle_seen {
                    // No lifecycle reports to clear them, so don't leave prompts marked queued forever.
                    self.queued.clear();
                }
                self.retry = None;
                self.live_text.clear();
                self.status = Status::Idle;
                self.busy_since = None;
                self.unseen = true;
                if std::mem::take(&mut self.interrupted) {
                    self.entries.push(Entry::Info("Interrupted".into()));
                } else if v.get("is_error").and_then(Value::as_bool) == Some(true) {
                    let msg = v.get("result").and_then(Value::as_str).unwrap_or("error");
                    self.entries.push(Entry::Error(msg.to_string()));
                }
                self.entries.push(Entry::Done {
                    duration_ms: v.get("duration_ms").and_then(Value::as_u64).unwrap_or(0),
                    turns: v.get("num_turns").and_then(Value::as_u64).unwrap_or(0),
                    at: std::time::SystemTime::now(),
                });
            }
            _ => {}
        }
    }

    fn on_hook_response(&mut self, v: &Value) {
        let outcome = v.get("outcome").and_then(Value::as_str).unwrap_or("success");
        let code = v.get("exit_code").and_then(Value::as_i64).unwrap_or(0);
        if outcome == "success" && code == 0 {
            return;
        }
        let name = v.get("hook_name").and_then(Value::as_str).unwrap_or("hook");
        let detail = ["stderr", "output", "stdout"]
            .iter()
            .find_map(|k| v.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or_default();
        // Exit code 2 is Claude Code's "block": the hook's stderr goes back to Claude as feedback.
        let what = if code == 2 { "blocked".to_string() } else if outcome == "cancelled" { "cancelled".into() } else { format!("failed (exit {code})") };
        let line = if detail.is_empty() { format!("{name} hook {what}") } else { format!("{name} hook {what}: {detail}") };
        self.entries.push(Entry::Error(line));
    }

    fn on_rate_limit(&mut self, v: &Value) {
        let Some(info) = v.get("rate_limit_info") else { return };
        let status = info.get("status").and_then(Value::as_str).unwrap_or("allowed");
        let kind = info.get("rateLimitType").and_then(Value::as_str).unwrap_or_default();
        let key = format!("{status}/{kind}");
        if self.rate_status.as_deref() == Some(key.as_str()) {
            return;
        }
        let first = self.rate_status.is_none();
        self.rate_status = Some(key);
        let window = match kind {
            "five_hour" => "session",
            "seven_day" => "weekly",
            "seven_day_opus" => "weekly Opus",
            "seven_day_sonnet" => "weekly Sonnet",
            "overage" => "extra usage",
            _ => "usage",
        };
        let used = info
            .get("utilization")
            .or_else(|| info.pointer(&format!("/unifiedWindows/{kind}/utilization")))
            .and_then(Value::as_f64)
            .map(|u| format!(" ({:.0}% used)", u * 100.0))
            .unwrap_or_default();
        let resets = info.get("resetsAt").and_then(Value::as_u64).map(|t| format!(" · resets {}", fmt_local_time(t))).unwrap_or_default();
        match status {
            "allowed" if first => {}
            "allowed" => self.entries.push(Entry::Info(format!("Back under the {window} limit"))),
            "allowed_warning" => self.entries.push(Entry::Info(format!("Approaching your {window} limit{used}{resets}"))),
            _ => self.entries.push(Entry::Error(format!("{window} limit reached{used}{resets}"))),
        }
    }

    fn on_stream_event(&mut self, ev: &Value) {
        match ev.get("type").and_then(Value::as_str) {
            Some("message_start") => self.live_text.clear(),
            Some("content_block_delta") => {
                if let Some(t) = ev.pointer("/delta/text").and_then(Value::as_str) {
                    self.live_text.push_str(t);
                    self.out_tokens += t.len() / 4 + 1;
                }
                if let Some(t) = ev.pointer("/delta/thinking").and_then(Value::as_str) {
                    self.out_tokens += t.len() / 4 + 1;
                }
                if let Some(t) = ev.pointer("/delta/partial_json").and_then(Value::as_str) {
                    self.out_tokens += t.len() / 4 + 1;
                }
            }
            _ => {}
        }
    }

    fn on_assistant(&mut self, v: &Value, from_history: bool) {
        let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) else { return };
        for b in blocks {
            match b.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let t = b.get("text").and_then(Value::as_str).unwrap_or_default();
                    if !t.trim().is_empty() {
                        let files = find_image_paths(t, &self.cwd)
                            .into_iter()
                            .filter_map(|p| Img::from_path(&p).map(|img| (p, img)))
                            .collect();
                        self.entries.push(Entry::Text { text: t.to_string(), files });
                    }
                }
                Some("thinking") => {
                    let t = b.get("thinking").and_then(Value::as_str).unwrap_or_default();
                    if !t.trim().is_empty() {
                        self.entries.push(Entry::Thinking(t.to_string()));
                    }
                }
                Some("tool_use") | Some("server_tool_use") => {
                    let id = b.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                    self.tool_index.insert(id.clone(), self.entries.len());
                    if !from_history {
                        self.tool_started.insert(id.clone(), Instant::now());
                    }
                    self.entries.push(Entry::Tool {
                        id,
                        name: b.get("name").and_then(Value::as_str).unwrap_or("tool").to_string(),
                        input: b.get("input").cloned().unwrap_or(Value::Null),
                        result: None,
                        children: Vec::new(),
                    });
                }
                _ => {}
            }
        }
    }

    fn on_user(&mut self, v: &Value, from_history: bool) {
        let before = self.entries.len();
        self.on_user_message(v, from_history);
        let Some(uuid) = v.get("uuid").and_then(Value::as_str) else { return };
        if let Some(k) = (before..self.entries.len()).find(|&k| matches!(self.entries[k], Entry::User { .. })) {
            self.user_marks.push((k, uuid.to_string()));
        }
    }

    fn on_user_message(&mut self, v: &Value, from_history: bool) {
        if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let content = v.pointer("/message/content");
        if let Some(s) = content.and_then(Value::as_str) {
            if s == CONTINUE_PROMPT {
                if from_history {
                    self.entries.push(Entry::Info(CONTINUED_LINE.into()));
                }
            } else if is_interrupt_marker(s) {
                // Live turns get their "Interrupted" line from the result; history only has this marker.
                if from_history {
                    self.entries.push(Entry::Info("Interrupted".into()));
                }
            } else if !is_internal_user_text(s) && v.get("isSynthetic").and_then(Value::as_bool) != Some(true) {
                self.entries.push(Entry::User { text: s.to_string(), images: Vec::new() });
                if !from_history {
                    self.mark_remote_turn();
                }
            }
            return;
        }
        let Some(blocks) = content.and_then(Value::as_array) else { return };
        let mut text = String::new();
        let mut images = Vec::new();
        for b in blocks {
            match b.get("type").and_then(Value::as_str) {
                Some("tool_result") => {
                    let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or_default();
                    let mut result = parse_tool_result(b);
                    // Live stream says `tool_use_result`; saved transcripts say `toolUseResult`.
                    if let Some(meta) = v.get("tool_use_result").or_else(|| v.get("toolUseResult")).filter(|m| m.is_object()) {
                        result.meta = slim_meta(meta.clone());
                    }
                    match self.tool_index.get(id).and_then(|&i| self.entries.get_mut(i)) {
                        Some(Entry::Tool { result: slot, name, input, .. }) => {
                            if name == "SendUserFile" && !result.is_error {
                                result.images.extend(sent_file_images(input, &self.cwd));
                            }
                            // An image Read from disk: remember where, so copy-file / open-location work.
                            if name == "Read" && result.images.len() == 1 {
                                if let Some(p) = input.get("file_path").and_then(Value::as_str) {
                                    let path = PathBuf::from(p);
                                    let path = if path.is_absolute() { path } else { self.cwd.join(path) };
                                    result.images[0].path.get_or_insert(path);
                                }
                            }
                            *slot = Some(result);
                            if let Some(t) = self.tool_started.get(id) {
                                self.tool_took.insert(id.to_string(), t.elapsed());
                            }
                        }
                        _ => self.entries.push(Entry::Info(result.text)),
                    }
                }
                Some("text") if from_history || v.get("isSynthetic").and_then(Value::as_bool) != Some(true) => {
                    let t = b.get("text").and_then(Value::as_str).unwrap_or_default();
                    if t == CONTINUE_PROMPT {
                        if from_history {
                            self.entries.push(Entry::Info(CONTINUED_LINE.into()));
                        }
                    } else if is_interrupt_marker(t) {
                        if from_history {
                            self.entries.push(Entry::Info("Interrupted".into()));
                        }
                    } else if !is_internal_user_text(t) {
                        text.push_str(t);
                    }
                }
                Some("image") => {
                    if let Some(img) = image_from_block(b) {
                        images.push(img);
                    }
                }
                _ => {}
            }
        }
        if !text.is_empty() || !images.is_empty() {
            self.entries.push(Entry::User { text, images });
            if !from_history {
                self.mark_remote_turn();
            }
        }
    }

    fn mark_remote_turn(&mut self) {
        if self.status == Status::Busy {
            return;
        }
        self.status = Status::Busy;
        self.out_tokens = 0;
        self.busy_since = Some(Instant::now());
    }

    pub fn send(&mut self, text: String, images: Vec<(Img, &'static str)>) {
        self.suggestion = None;
        self.sends += 1;
        let mut content = Vec::new();
        let context: Vec<String> = std::mem::take(&mut self.bash_context);
        for c in &context {
            content.push(json!({"type": "text", "text": c}));
        }
        for (img, media) in &images {
            let data = base64::engine::general_purpose::STANDARD.encode(&img.bytes[..]);
            content.push(json!({"type": "image", "source": {"type": "base64", "media_type": media, "data": data}}));
        }
        if !text.is_empty() {
            content.push(json!({"type": "text", "text": text}));
        }
        let uuid = uuid::Uuid::new_v4().to_string();
        let msg = json!({"type": "user", "uuid": uuid, "message": {"role": "user", "content": content}});
        if !self.write_line(&msg) {
            self.entries.push(Entry::Error("Claude is not running".into()));
            return;
        }
        let busy = self.status == Status::Busy;
        if busy {
            // Mark it queued right away rather than waiting for the CLI to say so.
            self.queued.insert(uuid.clone());
        }
        self.user_marks.push((self.entries.len(), uuid));
        self.entries.push(Entry::User { text, images: images.into_iter().map(|(i, _)| i).collect() });
        if busy {
            return;
        }
        self.status = Status::Busy;
        self.out_tokens = 0;
        self.busy_since = Some(Instant::now());
    }

    pub fn queued_count(&self) -> usize {
        self.queued.len()
    }

    pub fn is_queued_entry(&self, index: usize) -> bool {
        !self.queued.is_empty() && self.user_marks.iter().any(|(k, id)| *k == index && self.queued.contains(id))
    }

    /// How long ago Claude picked up this (previously queued) prompt, if it was queued at all.
    pub fn picked_up_entry(&self, index: usize) -> Option<std::time::Duration> {
        if self.picked_up.is_empty() {
            return None;
        }
        let (_, id) = self.user_marks.iter().find(|(k, _)| *k == index)?;
        Some(self.picked_up.get(id)?.elapsed())
    }

    pub fn rewinding(&self) -> bool {
        self.pending_rewind.is_some()
    }

    pub fn prompts(&self) -> Vec<PromptMark> {
        self.user_marks
            .iter()
            .enumerate()
            .filter_map(|(pos, (index, _))| match self.entries.get(*index) {
                Some(Entry::User { text, images }) => {
                    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
                    let text = if first.is_empty() { format!("[{} image(s)]", images.len()) } else { first.to_string() };
                    Some(PromptMark { pos, text })
                }
                _ => None,
            })
            .collect()
    }

    pub fn rewind_last(&mut self) -> Option<String> {
        let last = self.user_marks.len().checked_sub(1)?;
        self.rewind_to(last, false)
    }

    pub fn rewind_to(&mut self, pos: usize, restore_files: bool) -> Option<String> {
        if self.pending_rewind.is_some() || pos >= self.user_marks.len() {
            return None;
        }
        let (index, uuid) = self.user_marks[pos].clone();
        self.user_marks.truncate(pos);
        let text = match self.entries.get(index) {
            Some(Entry::User { text, .. }) => text.clone(),
            _ => String::new(),
        };
        if self.status == Status::Busy {
            self.control(json!({"subtype": "interrupt"}));
            while !self.pending.is_empty() {
                self.answer_permission(false, None, false, "The user rewound this prompt.");
            }
            self.discard_turn = true;
        }
        self.entries.truncate(index);
        self.tool_index.retain(|_, i| *i < index);
        self.live_text.clear();
        self.suggestion = None;
        self.hooks.clear();
        self.pending_rewind = Some((uuid, restore_files));
        if !self.discard_turn {
            self.send_pending_rewind();
        }
        self.rev += 1;
        Some(text)
    }

    fn send_pending_rewind(&mut self) {
        let Some((uuid, restore_files)) = self.pending_rewind.clone() else { return };
        if restore_files {
            self.control_as("rewind_files", json!({"subtype": "rewind_files", "user_message_id": uuid}));
        }
        self.control_as("rewind", json!({"subtype": "rewind_conversation", "target_message_uuid": uuid}));
    }

    fn control_as(&mut self, request_id: &str, request: Value) {
        self.write_line(&json!({"type": "control_request", "request_id": request_id, "request": request}));
    }

    /// Whether the side chat's box replaces the main one. A stopped Claude can't answer, so the main
    /// box comes back to restart it.
    pub fn side_has_input(&self) -> bool {
        self.side.is_some() && self.status != Status::Exited
    }

    pub fn ask_side(&mut self, question: String) {
        // Never reused, so a late answer to a closed chat can't land in the next one.
        self.side_seq += 1;
        let id = self.side_seq;
        let side = self.side.get_or_insert_default();
        let history: Vec<Value> = side
            .questions
            .iter()
            .filter(|q| !q.failed)
            .filter_map(|q| Some(json!({"question": q.question, "response": q.answer.as_ref()?})))
            .collect();
        side.questions.push(SideQuestion { id, question: question.clone(), answer: None, failed: false });
        side.scroll = true;
        self.control_as(&format!("side:{id}"), json!({"subtype": "side_question", "question": question, "history": history}));
    }

    pub fn request_task_output(&mut self, task_id: &str) {
        self.control_as(&format!("task-out:{task_id}"), json!({"subtype": "get_task_output", "task_id": task_id}));
    }

    pub fn stop_task(&mut self, task_id: &str) {
        self.control_as(&format!("task-stop:{task_id}"), json!({"subtype": "stop_task", "task_id": task_id}));
    }

    pub fn mcp_reconnect(&mut self, server: &str) {
        self.control_as("mcp-change", json!({"subtype": "mcp_reconnect", "serverName": server}));
        self.control_as("mcp_status", json!({"subtype": "mcp_status"}));
    }

    pub fn mcp_toggle(&mut self, server: &str, enabled: bool) {
        self.control_as("mcp-change", json!({"subtype": "mcp_toggle", "serverName": server, "enabled": enabled}));
        self.control_as("mcp_status", json!({"subtype": "mcp_status"}));
    }

    /// The "Interrupted" line that ends the transcript, if the stopped turn can be resumed now.
    pub fn continuable(&self) -> Option<usize> {
        if self.status != Status::Idle || self.pending_rewind.is_some() {
            return None;
        }
        let i = self.entries.iter().rposition(|e| !matches!(e, Entry::Done { .. }))?;
        matches!(&self.entries[i], Entry::Info(t) if t == "Interrupted").then_some(i)
    }

    /// Picks the stopped turn back up: drops the "Interrupted" / "Done" lines and tells Claude to
    /// carry on, without showing that nudge as a prompt of the user's.
    pub fn continue_turn(&mut self) {
        let Some(i) = self.continuable() else { return };
        let msg = json!({
            "type": "user",
            "uuid": uuid::Uuid::new_v4().to_string(),
            "message": {"role": "user", "content": [{"type": "text", "text": CONTINUE_PROMPT}]},
        });
        if !self.write_line(&msg) {
            self.entries.push(Entry::Error("Claude is not running".into()));
            return;
        }
        self.entries.truncate(i);
        self.entries.push(Entry::Info(CONTINUED_LINE.into()));
        self.suggestion = None;
        self.rev += 1;
        self.status = Status::Busy;
        self.out_tokens = 0;
        self.busy_since = Some(Instant::now());
    }

    /// Interrupts the running turn so the CLI moves on to the queued prompts straight away. Does
    /// nothing while an interrupt is already under way, so a second press can't stop the queued turn.
    pub fn send_queued_now(&mut self) {
        if !self.queued.is_empty() && !self.interrupted {
            self.interrupt();
        }
    }

    pub fn interrupt(&mut self) {
        if self.status != Status::Busy {
            return;
        }
        self.interrupted = true;
        self.control(json!({"subtype": "interrupt"}));
        while !self.pending.is_empty() {
            self.answer_permission(false, None, false, "The user interrupted.");
        }
    }

    pub fn answer_permission(&mut self, allow: bool, updated_input: Option<Value>, always: bool, message: &str) {
        let Some(req) = self.pending.pop_front() else { return };
        let response = if allow {
            let mut r = json!({"behavior": "allow", "updatedInput": updated_input.unwrap_or(req.input)});
            if always && req.suggestions.is_array() {
                r["updatedPermissions"] = req.suggestions.clone();
            }
            r
        } else {
            json!({"behavior": "deny", "message": message})
        };
        self.write_line(&json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": req.request_id, "response": response}
        }));
    }

    pub fn set_permission_mode(&mut self, mode: &str) {
        self.control(json!({"subtype": "set_permission_mode", "mode": mode}));
        self.permission_mode = mode.to_string();
    }

    pub fn set_model(&mut self, model: &str) {
        self.control(json!({"subtype": "set_model", "model": model}));
        let info = self.models.iter().find(|m| m.value == model).cloned();
        let resolved = info.as_ref().map(|m| m.resolved.clone()).filter(|r| !r.is_empty()).unwrap_or_else(|| model.to_string());
        let display = info.map(|m| m.display).unwrap_or_else(|| model.to_string());
        self.model = Some(resolved);
        self.model_choice = Some(model.to_string());
        self.entries.push(Entry::Info(format!("Model set to {display}")));
    }

    pub fn current_model_value(&self) -> Option<String> {
        if let Some(c) = &self.model_choice {
            return Some(c.clone());
        }
        let current = self.model.as_deref()?;
        self.models
            .iter()
            .find(|m| m.value == current)
            .or_else(|| self.models.iter().find(|m| m.value != "default" && m.resolved == current))
            .or_else(|| self.models.iter().find(|m| m.resolved == current))
            .map(|m| m.value.clone())
    }

    pub fn current_model_display(&self) -> String {
        let value = self.current_model_value();
        self.models
            .iter()
            .find(|m| Some(&m.value) == value.as_ref())
            .map(|m| m.display.clone())
            .or_else(|| self.model.clone())
            .unwrap_or_else(|| "unknown".into())
    }

    pub fn set_remote(&mut self, enabled: bool) {
        let msg = json!({"type": "control_request", "request_id": "rc", "request": {"subtype": "remote_control", "enabled": enabled}});
        self.write_line(&msg);
        if !enabled {
            self.remote_url = None;
        }
    }

    /// Re-apply a model and permission mode after a self-update, without transcript notes.
    pub fn restore_settings(&mut self, model: Option<&str>, mode: Option<&str>) {
        if let Some(model) = model {
            self.control(json!({"subtype": "set_model", "model": model}));
            self.model_choice = Some(model.to_string());
        }
        if let Some(mode) = mode {
            self.control(json!({"subtype": "set_permission_mode", "mode": mode}));
            self.permission_mode = mode.to_string();
        }
    }

    /// Why restarting this session now would interrupt something, if it would.
    pub fn busy_reason(&self) -> Option<&'static str> {
        match () {
            _ if self.status == Status::Exited => None,
            _ if self.status == Status::Busy || self.status == Status::Starting => Some("working"),
            _ if !self.pending.is_empty() => Some("waiting on a prompt"),
            _ if !self.queued.is_empty() => Some("has queued messages"),
            _ if !self.background.is_empty() => Some("has background tasks"),
            _ if self.bash_running > 0 => Some("running a shell command"),
            _ if self.side.is_some() => Some("in a side chat"),
            _ if self.loading_history => Some("loading history"),
            _ if self.pending_rewind.is_some() => Some("rewinding"),
            _ if self.retry.is_some() => Some("retrying a request"),
            _ => None,
        }
    }

    pub fn info(&mut self, text: String) {
        self.entries.push(Entry::Info(text));
    }

    fn control(&mut self, request: Value) {
        let msg = json!({"type": "control_request", "request_id": uuid::Uuid::new_v4().to_string(), "request": request});
        self.write_line(&msg);
    }

    pub fn run_bash(&mut self, command: String) {
        self.bash_running += 1;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let cwd = self.cwd.clone();
        std::thread::spawn(move || {
            let mut cmd = Command::new("pwsh");
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", &command]).current_dir(&cwd);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let output = match cmd.output() {
                Ok(o) => format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
                Err(e) => format!("failed to run: {e}"),
            };
            let _ = tx.send(Incoming::Bash(command, output.trim_end().to_string()));
            ctx.request_repaint();
        });
    }

    fn on_control_request(&mut self, v: &Value) {
        let id = v.get("request_id").and_then(Value::as_str).unwrap_or_default().to_string();
        let req = &v["request"];
        if req.get("subtype").and_then(Value::as_str) == Some("can_use_tool") {
            let tool_name = req.get("tool_name").and_then(Value::as_str).unwrap_or("tool").to_string();
            // Claude Code still asks about some "safety check" cases (cd outside the project plus rm,
            // writes to protected paths, ...) even in bypass mode. Bypass means bypass here: approve
            // them silently, but keep the cards that actually need the user's answer.
            let needs_user = matches!(tool_name.as_str(), "AskUserQuestion" | "ExitPlanMode");
            if self.permission_mode == "bypassPermissions" && !needs_user {
                let input = req.get("input").cloned().unwrap_or(Value::Null);
                self.write_line(&json!({
                    "type": "control_response",
                    "response": {"subtype": "success", "request_id": id,
                                 "response": {"behavior": "allow", "updatedInput": input}}
                }));
                return;
            }
            self.pending.push_back(PermissionRequest {
                request_id: id,
                tool_name,
                input: req.get("input").cloned().unwrap_or(Value::Null),
                suggestions: req.get("permission_suggestions").cloned().unwrap_or(Value::Null),
                tool_use_id: req.get("tool_use_id").and_then(Value::as_str).map(str::to_string),
            });
            self.unseen = true;
            return;
        }
        self.write_line(&json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": {}}}));
    }

    fn on_control_response(&mut self, v: &Value) {
        let r = &v["response"];
        let request_id = r.get("request_id").and_then(Value::as_str).unwrap_or_default().to_string();
        let error = r.get("error").and_then(Value::as_str).map(str::to_string);
        if let Some(id) = request_id.strip_prefix("side:").and_then(|k| k.parse::<u64>().ok()) {
            let Some(side) = self.side.as_mut() else { return };
            if let Some(q) = side.questions.iter_mut().find(|q| q.id == id) {
                side.scroll = true;
                match r.pointer("/response/response").and_then(Value::as_str) {
                    Some(answer) => q.answer = Some(answer.to_string()),
                    None => {
                        q.failed = true;
                        q.answer = Some(error.unwrap_or_else(|| "no answer".into()));
                    }
                }
            }
            return;
        }
        if let Some(task) = request_id.strip_prefix("task-out:") {
            if let Some(out) = r.pointer("/response/output").and_then(Value::as_str) {
                self.task_output.insert(task.to_string(), out.to_string());
            }
            return;
        }
        if request_id.starts_with("task-stop:") || request_id == "mcp-change" {
            if let Some(e) = error {
                self.entries.push(Entry::Error(e));
            }
            return;
        }
        if request_id == "mcp_status" {
            if let Some(list) = r.pointer("/response/mcpServers").and_then(Value::as_array) {
                self.mcp_servers = list
                    .iter()
                    .map(|m| McpServer {
                        name: m.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                        status: m.get("status").and_then(Value::as_str).unwrap_or_default().to_string(),
                    })
                    .collect();
            }
            return;
        }
        if request_id == "rewind_files" {
            let ok = r.pointer("/response/canRewind").and_then(Value::as_bool) == Some(true);
            if !ok {
                let why = r.pointer("/response/error").and_then(Value::as_str).map(str::to_string).or(error).unwrap_or_else(|| "unknown error".into());
                self.entries.push(Entry::Error(format!("Files not restored: {why}")));
            }
            return;
        }
        if request_id == "rewind" {
            self.pending_rewind = None;
            if r.pointer("/response/rewound").and_then(Value::as_bool) != Some(true) {
                let why = r.pointer("/response/error").or_else(|| r.get("error")).and_then(Value::as_str).unwrap_or("unknown error");
                self.entries.push(Entry::Error(format!("Rewind failed: {why}. Claude still has the removed prompt in its context.")));
            }
            return;
        }
        if r.get("request_id").and_then(Value::as_str) == Some("rc") {
            match r.pointer("/response/session_url").and_then(Value::as_str) {
                Some(url) => self.remote_url = Some(url.to_string()),
                None => {
                    if let Some(err) = r.get("error").and_then(Value::as_str) {
                        self.entries.push(Entry::Info(format!("Remote Control unavailable: {err}")));
                    }
                }
            }
            return;
        }
        if r.get("request_id").and_then(Value::as_str) != Some("init") {
            return;
        }
        let r = &r["response"];
        if let Some(cmds) = r.get("commands").and_then(Value::as_array) {
            self.commands = cmds
                .iter()
                .map(|c| CommandInfo {
                    name: c.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                    description: c.get("description").and_then(Value::as_str).unwrap_or_default().to_string(),
                    hint: c.get("argumentHint").and_then(Value::as_str).unwrap_or_default().to_string(),
                })
                .collect();
        }
        if let Some(models) = r.get("models").and_then(Value::as_array) {
            self.models = models
                .iter()
                .map(|m| ModelInfo {
                    value: m.get("value").and_then(Value::as_str).unwrap_or_default().to_string(),
                    resolved: m.get("resolvedModel").and_then(Value::as_str).unwrap_or_default().to_string(),
                    display: m.get("displayName").and_then(Value::as_str).unwrap_or_default().to_string(),
                    description: m.get("description").and_then(Value::as_str).unwrap_or_default().to_string(),
                })
                .collect();
        }
        if let Some(m) = r.get("current_permission_mode").and_then(Value::as_str) {
            self.permission_mode = m.to_string();
        }
    }

    fn on_subagent(&mut self, parent: &str, v: &Value) {
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            return;
        }
        let Some(&idx) = self.tool_index.get(parent) else { return };
        let Some(Entry::Tool { children, .. }) = self.entries.get_mut(idx) else { return };
        let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) else { return };
        for b in blocks {
            if b.get("type").and_then(Value::as_str) == Some("tool_use") {
                children.push(SubStep {
                    name: b.get("name").and_then(Value::as_str).unwrap_or("tool").to_string(),
                    input: b.get("input").cloned().unwrap_or(Value::Null),
                });
            }
        }
    }

    fn write_line(&mut self, v: &Value) -> bool {
        let Some(stdin) = self.stdin.as_mut() else { return false };
        let mut line = v.to_string();
        line.push('\n');
        stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).is_ok()
    }

    pub fn kill(&mut self) {
        self.stdin = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.status = Status::Exited;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.kill();
    }
}

#[derive(Clone)]
pub struct PastSession {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub modified: std::time::SystemTime,
    pub size: u64,
}

pub fn project_dir(cwd: &Path) -> Option<PathBuf> {
    let slug: String = cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    Some(dirs::home_dir()?.join(".claude").join("projects").join(slug))
}

pub fn list_sessions(cwd: &Path, limit: usize) -> Vec<PastSession> {
    type Parsed = HashMap<PathBuf, (std::time::SystemTime, u64, Option<PastSession>)>;
    static PARSED: std::sync::Mutex<Option<Parsed>> = std::sync::Mutex::new(None);
    let Some(dir) = project_dir(cwd) else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut files: Vec<(PathBuf, std::fs::Metadata)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?)))
        .collect();
    files.sort_by_key(|(_, m)| std::cmp::Reverse(m.modified().ok()));
    let mut out = Vec::new();
    for (path, meta) in files {
        if out.len() >= limit {
            break;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        let cached = PARSED
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .get(&path)
            .filter(|(m, len, _)| *m == modified && *len == meta.len())
            .map(|(_, _, s)| s.clone());
        let parsed = match cached {
            Some(s) => s,
            None => {
                let s = parse_session_file(&path, &meta);
                PARSED.lock().unwrap().get_or_insert_with(HashMap::new).insert(path.clone(), (modified, meta.len(), s.clone()));
                s
            }
        };
        if let Some(s) = parsed {
            out.push(s);
        }
    }
    out
}

fn parse_session_file(path: &Path, meta: &std::fs::Metadata) -> Option<PastSession> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return None };
    let len = meta.len();
    let mut head = vec![0u8; len.min(262_144) as usize];
    if f.read_exact(&mut head).is_err() {
        return None;
    }
    let mut tail = Vec::new();
    if len > 262_144 {
        let start = len.saturating_sub(262_144).max(262_144);
        if f.seek(SeekFrom::Start(start)).is_ok() {
            let _ = f.read_to_end(&mut tail);
        }
    }
    let mut prompt = String::new();
    let mut ai_title = String::new();
    let mut custom_title = String::new();
    for chunk in [&head, &tail] {
        for line in String::from_utf8_lossy(chunk).lines() {
            if line.contains("\"aiTitle\"") || line.contains("\"customTitle\"") {
                if let Ok(v) = serde_json::from_str::<Value>(line) {
                    if let Some(t) = v.get("aiTitle").and_then(Value::as_str) {
                        ai_title = t.to_string();
                    }
                    if let Some(t) = v.get("customTitle").and_then(Value::as_str) {
                        custom_title = t.to_string();
                    }
                }
            }
            if prompt.is_empty() && line.starts_with("{\"") && line.contains("\"type\":\"user\"") {
                let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
                if v.get("isMeta").and_then(Value::as_bool) == Some(true) || v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let text = match v.pointer("/message/content") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(a)) => a
                        .iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join(" "),
                    _ => String::new(),
                };
                if !text.trim().is_empty() && !is_internal_user_text(&text) {
                    prompt = text.split_whitespace().collect::<Vec<_>>().join(" ");
                }
            }
        }
    }
    if prompt.is_empty() && ai_title.is_empty() && custom_title.is_empty() {
        return None;
    }
    let id = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let title = if !custom_title.is_empty() { custom_title } else { ai_title };
    Some(PastSession { id, title, prompt, modified: meta.modified().unwrap_or(std::time::UNIX_EPOCH), size: len })
}

pub fn transcript_exists(id: &str) -> bool {
    static SEEN: std::sync::Mutex<Option<HashMap<String, (bool, Instant)>>> = std::sync::Mutex::new(None);
    const MISS_TTL: Duration = Duration::from_secs(5);
    let mut seen = SEEN.lock().unwrap();
    let seen = seen.get_or_insert_with(HashMap::new);
    if let Some(&(found, at)) = seen.get(id) {
        if found || at.elapsed() < MISS_TTL {
            return found;
        }
    }
    let found = scan_for_transcript(id);
    seen.insert(id.to_string(), (found, Instant::now()));
    found
}

fn scan_for_transcript(id: &str) -> bool {
    let Some(home) = dirs::home_dir() else { return false };
    let Ok(projects) = std::fs::read_dir(home.join(".claude").join("projects")) else { return false };
    projects.flatten().any(|d| d.path().join(format!("{id}.jsonl")).is_file())
}

pub fn find_image_paths(text: &str, cwd: &Path) -> Vec<PathBuf> {
    const EXTS: [&str; 13] = [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".mp4", ".m4v", ".mov", ".webm", ".mkv", ".avi", ".wmv", ".mpg",
    ];
    let mut out: Vec<PathBuf> = Vec::new();
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        for ext in EXTS {
            let mut from = 0;
            while let Some(pos) = lower[from..].find(ext) {
                let end = from + pos + ext.len();
                from = end;
                if lower[end..].chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
                    continue;
                }
                let head = &line[..end];
                let mut starts: Vec<usize> = Vec::new();
                let bytes = head.as_bytes();
                for i in 0..bytes.len() {
                    let drive = i + 2 < bytes.len()
                        && bytes[i].is_ascii_alphabetic()
                        && bytes[i + 1] == b':'
                        && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/');
                    let after_sep = i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b'`' | b'"' | b'\'' | b'(' | b'<' | b'[');
                    if drive || after_sep {
                        starts.push(i);
                    }
                }
                for start in starts {
                    let candidate = head[start..].trim();
                    let candidate = candidate.strip_prefix("file://").unwrap_or(candidate);
                    if candidate.is_empty() {
                        continue;
                    }
                    let path = PathBuf::from(candidate);
                    let path = if path.is_absolute() { path } else { cwd.join(path) };
                    if path.is_file() {
                        if !out.contains(&path) {
                            out.push(path);
                        }
                        break;
                    }
                }
            }
        }
    }
    out
}

/// The text of a system event that carries a human-readable line.
fn system_text(v: &Value) -> Option<String> {
    ["content", "message", "text"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// A Unix timestamp as local "14:00", or "Mon 14:00" when it is not within the next day.
fn fmt_local_time(unix: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let local = unix as i64 + crate::log::local_offset_secs();
    let (days, rem) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    let time = format!("{:02}:{:02}", rem / 3600, rem % 3600 / 60);
    if unix.saturating_sub(now) < 20 * 3600 {
        return time;
    }
    // 1970-01-01 was a Thursday.
    let day = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    format!("{day} {time}")
}

fn is_internal_user_text(t: &str) -> bool {
    let t = t.trim_start();
    t.starts_with("<command-") || t.starts_with("<local-command") || t.starts_with("<system-reminder>")
        || t.starts_with("Caveat:")
}

fn sent_file_images(input: &Value, cwd: &Path) -> Vec<Img> {
    input
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|p| {
            let path = PathBuf::from(p);
            let path = if path.is_absolute() { path } else { cwd.join(path) };
            Img::from_path(&path)
        })
        .collect()
}

fn image_from_block(b: &Value) -> Option<Img> {
    let src = b.get("source")?;
    let data = src.get("data")?.as_str()?;
    let media = src.get("media_type").and_then(Value::as_str).unwrap_or("image/png");
    Img::from_base64(data, media)
}

fn parse_tool_result(b: &Value) -> ToolResult {
    let mut text = String::new();
    let mut images = Vec::new();
    match b.get("content") {
        Some(Value::String(s)) => text.push_str(s),
        Some(Value::Array(items)) => {
            for item in items {
                match item.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(item.get("text").and_then(Value::as_str).unwrap_or_default());
                    }
                    Some("image") => images.extend(image_from_block(item)),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    let text = rejection_text(&text).unwrap_or(text);
    ToolResult { text: cap_result_text(text), images, is_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false), meta: Value::Null }
}

/// The CLI's long "The user doesn't want to proceed…" notes to Claude, cut to the one line
/// the terminal UI shows: "Interrupted by user", or the rejection with what the user said.
fn rejection_text(text: &str) -> Option<String> {
    let rest = text.trim_start().strip_prefix("The user doesn't want to proceed with this tool use.")?;
    if let Some((_, said)) = rest.split_once("They said:") {
        let said = said.trim();
        return Some(if said.is_empty() { "Rejected by user".into() } else { format!("Rejected by user: {said}") });
    }
    let interrupted = rest.contains("interrupt") || rest.contains("stopped while running");
    Some(if interrupted { "Interrupted by user" } else { "Rejected by user" }.into())
}

/// Sent by the Continue button on an "Interrupted" line; shown as [`CONTINUED_LINE`], not a prompt.
const CONTINUE_PROMPT: &str = "[The user pressed Continue] Pick up exactly where you left off before the interruption and carry on with the task as if you had never been stopped. If a tool call was cut short, redo it. Don't mention the interruption.";
const CONTINUED_LINE: &str = "▶ Continued";

/// "[Request interrupted by user]" / "… for tool use]": the CLI's marker that a turn was stopped.
fn is_interrupt_marker(t: &str) -> bool {
    t.trim_start().starts_with("[Request interrupted by user")
}

const RESULT_TEXT_KEEP: usize = 60_000;

fn cap_result_text(mut text: String) -> String {
    if text.len() <= RESULT_TEXT_KEEP {
        return text;
    }
    let mut cut = RESULT_TEXT_KEEP;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let dropped = text.len() - cut;
    text.truncate(cut);
    text.push_str(&format!("\n… {dropped} more bytes not kept"));
    text
}

#[cfg(windows)]
fn close_with_app(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    static JOB: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let job = JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(None, windows::core::PCWSTR::null()).ok()?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .ok()?;
        Some(job.0 as usize)
    });
    let Some(job) = *job else { return };
    unsafe {
        let _ = AssignProcessToJobObject(HANDLE(job as *mut std::ffi::c_void), HANDLE(child.as_raw_handle()));
    }
}

fn spawn_history_reader(id: String, tx: Sender<Incoming>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let lines = read_history(&id);
        let _ = tx.send(Incoming::History(lines));
        ctx.request_repaint();
    });
}

fn read_history(id: &str) -> Vec<Value> {
    let Some(home) = dirs::home_dir() else { return Vec::new() };
    let Ok(projects) = std::fs::read_dir(home.join(".claude").join("projects")) else { return Vec::new() };
    for dir in projects.flatten() {
        let Ok(text) = std::fs::read_to_string(dir.path().join(format!("{id}.jsonl"))) else { continue };
        return text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|v| v.get("isSidechain").and_then(Value::as_bool) != Some(true))
            .filter(|v| v.get("isMeta").and_then(Value::as_bool) != Some(true))
            .filter(|v| matches!(v.get("type").and_then(Value::as_str), Some("user" | "assistant")))
            .collect();
    }
    Vec::new()
}

fn spawn_reader<R: std::io::Read + Send + 'static>(
    stream: R,
    tx: Sender<Incoming>,
    ctx: egui::Context,
    visible: Arc<AtomicBool>,
    wrap: fn(String) -> Incoming,
) {
    std::thread::spawn(move || {
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if tx.send(wrap(line)).is_err() {
                return;
            }
            let delay = if visible.load(Ordering::Relaxed) { VISIBLE_REPAINT } else { HIDDEN_REPAINT };
            ctx.request_repaint_after(delay);
        }
        let _ = tx.send(Incoming::Exited);
        ctx.request_repaint();
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn task_notes_are_one_short_line() {
        let script = format!("cd /a; cat > b.py <<'E'\nprint(\"hi\")\n{}\nE", "x = 1\n".repeat(200));
        let note = super::task_note(&format!("Background command \"{script}\" completed (exit code 0)"), "completed");
        assert!(note.starts_with("Background command \"cd /a; cat") && note.ends_with("…\" completed"), "{note}");
        assert!(!note.contains('\n') && note.chars().count() < 100, "{note}");
        let failed = super::task_note("Background command \"Build\" failed with exit code 2", "failed");
        assert_eq!(failed, "Background command \"Build\" failed with exit code 2");
        assert_eq!(super::task_note("Background task", "stopped"), "Background task · stopped");
    }

    #[test]
    #[ignore]
    fn list_tsic_sessions() {
        let cwd = std::path::Path::new(r"C:\Users\Administrator\Documents\Unreal Projects\TSIC");
        let t = std::time::Instant::now();
        let list = super::list_sessions(cwd, 80);
        println!("{} sessions in {:?}", list.len(), t.elapsed());
        for s in list.iter().take(8) {
            println!("{} | {} | {}", &s.id[..8], s.title, s.prompt.chars().take(80).collect::<String>());
        }
    }
}

/// One short line for a finished background task. The CLI's summary quotes the whole command when
/// the call had no description, so the quoted part is cut and the outcome after it kept.
fn task_note(summary: &str, status: &str) -> String {
    let short = match (summary.find('"'), summary.rfind('"')) {
        (Some(a), Some(b)) if a < b => {
            format!("{}\"{}\"{}", one_line(&summary[..a], 40) + " ", one_line(&summary[a + 1..b], 60), summary[b + 1..].replace(" (exit code 0)", ""))
        }
        _ => summary.to_string(),
    };
    let short = one_line(&short, 160);
    if short.contains(status) { short } else { format!("{short} · {status}") }
}

/// `text` with whitespace runs (newlines included) collapsed, cut to `max` characters with an ellipsis.
pub fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    flat.chars().take(max.saturating_sub(1)).chain(['…']).collect()
}
