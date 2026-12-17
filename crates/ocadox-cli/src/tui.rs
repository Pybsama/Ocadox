//! `ocadox chat` as a full-screen terminal app: the conversation scrolls above,
//! you type below, and a bar at the top shows what's loaded on the GPU and
//! what the brain is doing. Each step shows which of your models took it and
//! why; tool calls, checks and answers stream in as they happen. Ask or Do
//! (Tab), / for commands, @ for files, y/n for commands that need approval.
//!
//! The brain panel on the right (Ctrl+B) shows, live, which model the brain
//! picks for each kind of work, what's loaded and how much VRAM it takes, the
//! governor's limits and whether it has paused work, and every model's state.
//! A second bar shows the GPU, CPU and RAM. /limit, /pause, /resume, /routing,
//! /pin and /offline change them from here.

use ocadox_core::engine::Engine;
use ocadox_core::run::Run;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::{execute, terminal};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub struct Opts {
    pub agent: Option<String>,
    pub scope: Option<String>,
    pub quiet: bool,
    pub yes: bool,
}

const LOCAL: &[(&str, &str)] = &[
    ("/diff", "show the last task's changes"),
    ("/merge", "take the changes into your project"),
    ("/discard", "drop the changes"),
    ("/new", "start a new task with the next message"),
    ("/stop", "stop the task that's running"),
    ("/brain", "which model the brain picks for each kind of work, and why"),
    ("/keep", "keep the best set of models loaded on the GPU"),
    ("/models", "every model: ready or not, loaded, VRAM, best skills"),
    ("/governor", "the hardware limits and whether work is paused"),
    ("/limit", "set a limit: vram 20, power 300, temp 80, cpu 50, ram 32, runs 1 (off to clear)"),
    ("/pause", "pause model work (running steps wait)"),
    ("/resume", "let work go on"),
    ("/routing", "how the brain picks: learned, scores or rules"),
    ("/pin", "always use a model for a kind of work: /pin code qwen-27b (no model: unpin)"),
    ("/offline", "keep everything on your network: on or off"),
    ("/panel", "show or hide the brain panel (Ctrl+B)"),
    ("/model", "pick a model for this session, or let the brain pick (Ctrl+X m)"),
    ("/agent", "pick an agent or worker for this session (Ctrl+X a, Shift+Tab)"),
    ("/tasks", "earlier tasks: pick one to continue (Ctrl+X l)"),
    ("/undo", "take back the last step's changes (Ctrl+X u)"),
    ("/redo", "bring back what undo took (Ctrl+X r)"),
    ("/btw", "a side question that doesn't touch the task"),
    ("/editor", "write the message in your editor (Ctrl+X e)"),
    ("/copy", "copy the last answer (Ctrl+X y)"),
    ("/clear", "clear the screen"),
    ("/help", "keys and commands"),
    ("/quit", "leave (changes not merged stay on their branch)"),
];

const HELP: &str = "Enter sends, Alt+Enter or Ctrl+J adds a line. Tab switches Ask and Do; Shift+Tab picks an agent or worker. \
Ctrl+P lists everything you can do. Ctrl+X then: m model, a agent, l earlier tasks, n new task, u undo, r redo, e editor, y copy the last answer, b panel, Enter queue the message. F2 switches between models you've picked.\n\
/ for commands (/image, /music, your own), @ for a file (@src/main.rs#10-40 for lines), ! to run a shell command. \
In Do, each message continues the last task until you /merge or /discard it. Esc stops a running task; typing while it works tells it something.";

fn dim() -> Style {
    Style::default().fg(Color::DarkGray)
}

#[derive(Clone, Copy, PartialEq)]
enum PickKind {
    Palette,
    Model,
    Agent,
    Task,
}

struct Picker {
    kind: PickKind,
    title: String,
    items: Vec<(String, String, String)>,
    filter: String,
    sel: usize,
}

impl Picker {
    fn shown(&self) -> Vec<&(String, String, String)> {
        let f = self.filter.to_lowercase();
        self.items.iter().filter(|i| f.is_empty() || i.0.to_lowercase().contains(&f) || i.1.to_lowercase().contains(&f)).collect()
    }
}

/// Copy text to the clipboard through the terminal (OSC 52), which works
/// over SSH too and in most terminals, Windows Terminal included.
fn copy(text: &str) {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = text.as_bytes();
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    use std::io::Write;
    let _ = write!(std::io::stdout(), "\x1b]52;c;{out}\x07");
    let _ = std::io::stdout().flush();
}

/// "@path#20-45" mentions: the lines themselves go along with the message.
fn line_ranges(ws: &str, text: &str) -> String {
    let mut extra = String::new();
    for w in text.split_whitespace() {
        let Some(m) = w.strip_prefix('@') else { continue };
        let Some((path, range)) = m.split_once('#') else { continue };
        let (a, b) = range.split_once('-').unwrap_or((range, range));
        let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) else { continue };
        if let Ok(src) = std::fs::read_to_string(std::path::Path::new(ws).join(path)) {
            let lines: Vec<&str> = src.lines().skip(a.saturating_sub(1)).take(b.saturating_sub(a) + 1).collect();
            extra += &format!("\n\nLines {a}-{b} of {path}:\n```\n{}\n```", lines.join("\n"));
        }
    }
    extra
}

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Ask,
    Do,
}

struct App {
    engine: Arc<Engine>,
    opts: Opts,
    ws: String,
    lines: Vec<Line<'static>>,
    input: Vec<char>,
    cursor: usize,
    mode: Mode,
    current: Option<Arc<Run>>,
    running: Option<String>,
    approval: Option<(String, String)>,
    plan: Option<String>,
    scroll: usize,
    history: Vec<String>,
    hist_at: Option<usize>,
    pop: Vec<(String, String)>,
    pop_sel: usize,
    files: Option<Vec<String>>,
    commands: Vec<(String, String)>,
    doing: String,
    asking: bool,
    spin: usize,
    /// The latest hardware reading, governor state and engine snapshot.
    hw: Value,
    gov: Value,
    snap: Value,
    panel: bool,
    ticks: usize,
    /// Ctrl+X was pressed: the next key is a shortcut.
    leader: bool,
    /// A list to pick from (Ctrl+P, models, agents, tasks).
    picker: Option<Picker>,
    /// This session's choices: one model for everything, an agent or worker.
    model: Option<String>,
    /// Models picked this session, newest first (None: the brain), for F2.
    recent: Vec<Option<String>>,
    agent: Option<String>,
    /// Messages waiting for the running task to finish.
    queue: Vec<String>,
    last_answer: String,
    want_editor: bool,
    /// A task just ended: start the next queued message.
    queue_due: bool,
    quit: bool,
}

impl App {
    fn push(&mut self, l: Line<'static>) {
        self.lines.push(l);
    }

    fn say(&mut self, style: Style, text: &str) {
        for l in text.lines() {
            self.push(Line::from(Span::styled(l.to_string(), style)));
        }
    }

    fn blank(&mut self) {
        self.push(Line::default());
    }

    /// Markdown-ish text: code blocks and headings stand out.
    fn rich(&mut self, text: &str) {
        let mut code = false;
        for l in text.lines() {
            if l.trim_start().starts_with("```") {
                code = !code;
                continue;
            }
            let st = if code {
                Style::default().fg(Color::Cyan)
            } else if l.starts_with('#') {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let t = if code { format!("  {l}") } else { l.trim_start_matches('#').trim_start().to_string() };
            self.push(Line::from(Span::styled(t, st)));
        }
    }

    fn diff(&mut self, text: &str) {
        if text.trim().is_empty() {
            self.say(dim(), "No changes yet.");
            return;
        }
        for l in text.lines().take(2000) {
            let st = if l.starts_with("diff --git") {
                Style::default().add_modifier(Modifier::BOLD)
            } else if l.starts_with('+') && !l.starts_with("+++") {
                Style::default().fg(Color::Green)
            } else if l.starts_with('-') && !l.starts_with("---") {
                Style::default().fg(Color::Red)
            } else if l.starts_with("@@") {
                Style::default().fg(Color::Cyan)
            } else {
                dim()
            };
            self.push(Line::from(Span::styled(l.to_string(), st)));
        }
    }

    fn text(&self) -> String {
        self.input.iter().collect()
    }

    fn set_text(&mut self, t: &str) {
        self.input = t.chars().collect();
        self.cursor = self.input.len();
    }

    /// The word being typed, if it starts with / or @: (start index, word).
    fn token(&self) -> Option<(usize, String)> {
        let before: String = self.input[..self.cursor].iter().collect();
        let start = before.rfind(char::is_whitespace).map(|i| i + 1).unwrap_or(0);
        let word = &before[start..];
        let start_chars = before[..start].chars().count();
        (word.starts_with('/') && start == 0 || word.starts_with('@')).then(|| (start_chars, word.to_string()))
    }

    fn update_pop(&mut self) {
        self.pop.clear();
        self.pop_sel = 0;
        let Some((_, w)) = self.token() else { return };
        let q = w[1..].to_lowercase();
        if w.starts_with('/') {
            // Making commands first, then this screen's own, then the rest.
            const MAKE: &[&str] = &["/image", "/video", "/paint", "/promo", "/voice", "/music", "/sound", "/book"];
            let mut all: Vec<(String, String)> = self.commands.iter().filter(|c| MAKE.contains(&c.0.as_str())).cloned().collect();
            all.extend(LOCAL.iter().map(|(n, d)| (n.to_string(), d.to_string())));
            all.extend(self.commands.iter().filter(|c| !MAKE.contains(&c.0.as_str())).cloned());
            self.pop = all.into_iter().filter(|(n, _)| n[1..].starts_with(&q)).take(10).collect();
        } else {
            if self.files.is_none() {
                let out = std::process::Command::new("git").args(["ls-files"]).current_dir(&self.ws).output().ok();
                let mut f: Vec<String> = out.map(|o| String::from_utf8_lossy(&o.stdout).lines().map(String::from).collect()).unwrap_or_default();
                let workers = ocadox_core::workers::names(&self.engine);
                f.splice(0..0, workers.into_iter().map(|w| format!("{w} (worker)")));
                self.files = Some(f);
            }
            self.pop = self.files.iter().flatten().filter(|f| f.to_lowercase().contains(&q)).take(8).map(|f| (format!("@{}", f.trim_end_matches(" (worker)")), if f.ends_with("(worker)") { "worker".into() } else { String::new() })).collect();
        }
    }

    fn choose(&mut self) {
        let Some((start, _)) = self.token() else { return };
        let Some((name, _)) = self.pop.get(self.pop_sel).cloned() else { return };
        let rest: Vec<char> = self.input[self.cursor..].to_vec();
        self.input.truncate(start);
        self.input.extend(name.chars());
        self.input.push(' ');
        self.cursor = self.input.len();
        self.input.extend(rest);
        self.pop.clear();
        // Making commands change things.
        if name.starts_with('/') && !LOCAL.iter().any(|(n, _)| *n == name) {
            self.mode = Mode::Do;
        }
    }
}

/// Wrap a line of styled spans to `width` columns, breaking at spaces when it can.
fn wrap(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    let width = width.max(10);
    let mut out: Vec<Line<'static>> = vec![];
    let mut cur: Vec<Span<'static>> = vec![];
    let mut cur_w = 0;
    for span in &line.spans {
        let mut rest: &str = &span.content;
        while !rest.is_empty() {
            let room = width - cur_w;
            let n = rest.chars().count();
            if n <= room {
                cur.push(Span::styled(rest.to_string(), span.style));
                cur_w += n;
                break;
            }
            let byte_at = rest.char_indices().nth(room).map(|(i, _)| i).unwrap_or(rest.len());
            let cut = rest[..byte_at].rfind(' ').filter(|&i| i > 0).map(|i| i + 1).unwrap_or(if cur_w > 0 { 0 } else { byte_at });
            if cut > 0 {
                cur.push(Span::styled(rest[..cut].to_string(), span.style));
                rest = &rest[cut..];
            }
            out.push(Line::from(std::mem::take(&mut cur)));
            cur_w = 0;
        }
    }
    out.push(Line::from(cur));
    out
}

fn short(s: &str, n: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > n {
        format!("{}…", one.chars().take(n).collect::<String>())
    } else {
        one
    }
}

const WHAT: &[(&str, &str)] = &[("plan", "planning"), ("code", "coding"), ("reason", "thinking"), ("write", "writing"), ("fast", "quick work"), ("vision", "looking"), ("read", "reading the web"), ("review", "review")];

fn what(kind: &str) -> String {
    WHAT.iter().find(|w| w.0 == kind).map(|w| w.1.to_string()).unwrap_or_else(|| kind.to_string())
}

impl App {
    fn on_event(&mut self, e: &Value) {
        let s = |k: &str| e[k].as_str().unwrap_or("").to_string();
        let mine = self.running.as_deref().is_some_and(|r| e["runId"].as_str().is_none_or(|x| x == r));
        match s("type").as_str() {
            "route" if mine => {
                let kind = e["kind"].as_str().map(String::from).unwrap_or_else(|| s("stepId"));
                self.doing = format!("{} on {}", what(&kind), s("model"));
                self.push(Line::from(vec![Span::styled("◆ ", Style::default().fg(Color::Magenta)), Span::styled(s("model"), Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)), Span::styled(format!("  {}", s("reason")), dim())]));
            }
            "step" if mine => {
                let st = e["step"]["status"].as_str().unwrap_or("");
                let model = e["step"]["model"].as_str().unwrap_or("");
                let kind = what(e["step"]["kind"].as_str().unwrap_or(""));
                match st {
                    "working" => self.doing = format!("{kind} on {model}"),
                    "done" | "failed" => {
                        let (mark, c) = if st == "done" { ("✓", Color::Green) } else { ("✗", Color::Red) };
                        // A question's answer comes next in full; don't print it twice.
                        let summary = if self.asking && st == "done" { String::new() } else { short(e["step"]["summary"].as_str().unwrap_or(""), 400) };
                        self.push(Line::from(vec![Span::styled(format!("{mark} "), Style::default().fg(c)), Span::styled(format!("{kind} ({model}) "), dim()), Span::raw(summary)]));
                    }
                    _ => {}
                }
            }
            "tool" if mine => {
                let args = short(&e["args"].to_string(), 90);
                let failed = !e["ok"].as_bool().unwrap_or(true);
                self.push(Line::from(vec![Span::styled(format!("  · {} ", s("tool")), Style::default().fg(Color::Cyan)), Span::styled(args, dim()), Span::styled(if failed { " failed" } else { "" }, Style::default().fg(Color::Red))]));
            }
            "check" if mine => {
                let ok = e["ok"].as_bool().unwrap_or(false);
                self.push(Line::from(vec![Span::styled(if ok { "  check passed: " } else { "  check failed: " }, Style::default().fg(if ok { Color::Green } else { Color::Red })), Span::styled(s("command"), dim())]));
            }
            "repair" if mine => self.say(Style::default().fg(Color::Yellow), &format!("  ↺ {}: {}", s("model"), if e["fixed"].as_bool().unwrap_or(false) { "fixed a bad tool call" } else { "asked to retry a bad tool call" })),
            "spill" => self.say(Style::default().fg(Color::Yellow), &format!("  ! {}", s("text"))),
            "stuck" if mine => self.say(Style::default().fg(Color::Yellow), &format!("  ⟲ {}: {}", s("model"), s("text"))),
            "model" => self.doing = format!("{} {}", s("id"), s("state")),
            "answer" if mine => {
                self.blank();
                self.push(Line::from(Span::styled(format!("Answer ({})", s("model")), Style::default().add_modifier(Modifier::BOLD))));
                let t = s("text");
                self.rich(&t);
                self.last_answer = t;
            }
            "receipt" if mine => {
                let r = &e["receipt"];
                self.say(dim(), &format!("  {}s, {} tokens in, {} out{}", r["seconds"], r["tokens_in"], r["tokens_out"], r["cost"].as_f64().filter(|c| *c >= 0.001).map(|c| format!(", {c:.3} {} of power", r["currency"].as_str().unwrap_or(""))).unwrap_or_default()));
            }
            "approval" => {
                if self.opts.yes {
                    self.engine.approvals.answer(&s("id"), true, false);
                } else {
                    self.approval = Some((s("id"), s("command")));
                    self.push(Line::from(vec![Span::styled("  Allow this command? ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)), Span::raw(s("command")), Span::styled("  y = yes, n = no, a = always", dim())]));
                }
            }
            "plan-review" if mine => {
                self.blank();
                self.push(Line::from(Span::styled("The plan", Style::default().add_modifier(Modifier::BOLD))));
                for st in e["steps"].as_array().into_iter().flatten() {
                    self.push(Line::from(vec![Span::styled(format!("  {} {}: ", st["id"].as_str().unwrap_or(""), what(st["kind"].as_str().unwrap_or(""))), dim()), Span::raw(st["goal"].as_str().unwrap_or("").to_string())]));
                }
                self.say(Style::default().fg(Color::Yellow), "  Enter to start it, or type what to change.");
                self.plan = Some(s("runId"));
            }
            "run" if mine => {
                let st = s("state");
                if ["done", "failed", "stopped"].contains(&st.as_str()) {
                    let id = self.running.take().unwrap_or_default();
                    self.doing.clear();
                    self.finished(&id, &st, &s("detail"));
                }
            }
            "hw" => self.hw = e["sample"].clone(),
            "governor" => {
                let paused = e["paused"].as_bool().unwrap_or(false);
                let reasons: Vec<String> = e["reasons"].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(String::from)).collect();
                if paused {
                    self.push(Line::from(vec![Span::styled("⏸ The governor paused work: ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)), Span::raw(reasons.join(", "))]));
                } else {
                    self.push(Line::from(Span::styled("▶ The governor let work go on.", Style::default().fg(Color::Green))));
                }
                self.gov["paused"] = json!(paused);
                self.gov["reasons"] = json!(reasons);
            }
            "log" if s("level") == "warn" || s("level") == "error" => self.say(Style::default().fg(Color::Yellow), &format!("  {}", s("text"))),
            _ => {}
        }
    }

    fn finished(&mut self, id: &str, state: &str, detail: &str) {
        let run = self.engine.runs.lock().unwrap().iter().find(|r| r.id == id).cloned();
        self.blank();
        match state {
            "done" => {
                if run.as_ref().is_some_and(|r| r.mode == "build") {
                    self.push(Line::from(vec![Span::styled("Done. ", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)), Span::styled("Keep going with another message, or /diff, /merge, /discard.", dim())]));
                }
            }
            s => self.push(Line::from(vec![Span::styled(format!("{} ", if s == "stopped" { "Stopped." } else { "Didn't finish." }), Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)), Span::raw(detail.to_string())])),
        }
        if let Some(r) = run.filter(|r| r.mode == "build") {
            self.current = Some(r);
        }
        self.queue_due = true;
    }

    async fn submit(&mut self) {
        let text = self.text().trim().to_string();
        self.set_text("");
        self.pop.clear();
        self.scroll = 0;
        // The plan is waiting: Enter starts it, words change it.
        if let Some(id) = self.plan.take() {
            let (m, arg) = if text.is_empty() { ("approvePlan", Value::Null) } else { ("replan", json!(text)) };
            if let Err(e) = self.engine.call(m, vec![json!(id), arg]).await {
                self.say(Style::default().fg(Color::Red), &e.to_string());
            }
            return;
        }
        if text.is_empty() {
            return;
        }
        // ! runs a shell command here, like OpenCode's shell mode.
        if let Some(cmd) = text.strip_prefix('!') {
            self.history.push(text.clone());
            self.shell(cmd.trim()).await;
            return;
        }
        self.history.push(text.clone());
        self.hist_at = None;
        let (cmd, rest) = text.split_once(' ').map(|(c, r)| (c, r.trim())).unwrap_or((text.as_str(), ""));
        let id = self.current.as_ref().map(|r| json!(r.id));
        match cmd {
            "/quit" | "/exit" | "/q" => self.quit = true,
            "/help" | "/?" => self.say(dim(), HELP),
            "/clear" => self.lines.clear(),
            "/brain" => {
                self.blank();
                self.push(Line::from(Span::styled("The brain's picks right now", Style::default().add_modifier(Modifier::BOLD))));
                for skill in ["plan", "code", "reason", "write", "fast", "vision"] {
                    match self.engine.router.route(skill) {
                        Ok(r) => self.push(Line::from(vec![Span::styled(format!("  {:<12}", what(skill)), dim()), Span::styled(r.model.clone(), Style::default().fg(Color::Magenta)), Span::styled(format!("  {}", r.reason), dim())])),
                        Err(e) => self.say(dim(), &format!("  {:<12}{e}", what(skill))),
                    }
                }
                let loaded: Vec<String> = self.engine.scheduler.resident().keys().cloned().collect();
                self.say(dim(), &format!("  Loaded now: {}", if loaded.is_empty() { "nothing".into() } else { loaded.join(", ") }));
            }
            "/keep" => {
                let p = ocadox_core::keep::plan(&self.engine);
                let ids: Vec<String> = p["keep"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(String::from)).collect();
                match ocadox_core::keep::apply(&self.engine, &ids).await {
                    Ok(r) => self.say(Style::default().fg(Color::Green), &format!("Keeping loaded: {} ({} of {} GB).", ids.join(", "), r["gb"], r["budget"])),
                    Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
                }
            }
            "/panel" => self.panel = !self.panel,
            "/model" => self.open_picker(PickKind::Model).await,
            "/agent" => self.open_picker(PickKind::Agent).await,
            "/tasks" => self.open_picker(PickKind::Task).await,
            "/editor" => self.want_editor = true,
            "/copy" => {
                if self.last_answer.is_empty() {
                    self.say(dim(), "No answer to copy yet.");
                } else {
                    copy(&self.last_answer);
                    self.say(dim(), "Copied the last answer.");
                }
            }
            "/undo" => match &self.current {
                Some(r) => match self.engine.call("undo", vec![json!(r.id)]).await {
                    Ok(v) if v["ok"] == false || v == json!(false) => self.say(dim(), "Nothing to undo."),
                    Ok(_) => self.say(Style::default().fg(Color::Green), "Took back the last step's changes."),
                    Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
                },
                None => self.say(dim(), "Nothing to undo."),
            },
            "/redo" => match &self.current {
                Some(r) => match self.engine.call("redo", vec![json!(r.id)]).await {
                    Ok(v) if v["ok"] == true => self.say(Style::default().fg(Color::Green), "Brought back what undo took."),
                    Ok(_) => self.say(dim(), "Nothing to redo. (New work since the undo replaces it.)"),
                    Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
                },
                None => self.say(dim(), "Nothing to redo."),
            },
            "/btw" if rest.is_empty() => self.say(dim(), "Ask what? For example: /btw what does save_world return?"),
            "/btw" => {
                self.blank();
                self.push(Line::from(vec![Span::styled("› btw ", Style::default().fg(Color::Cyan)), Span::raw(rest.to_string())]));
                match self.engine.start_run_opts(rest, ocadox_core::engine::RunOpts { mode: Some("ask".into()), quiet: Some(true), pins: self.pins(), ..Default::default() }) {
                    Ok(r) => {
                        self.asking = true;
                        self.running = Some(r.id.clone());
                    }
                    Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
                }
            }
            "/models" => self.models(),
            "/governor" => self.governor(),
            "/pause" | "/resume" => {
                let on = cmd == "/pause";
                match self.engine.call("setGovernor", vec![json!({"paused": on})]).await {
                    Ok(g) => {
                        self.gov = g;
                        self.say(Style::default().fg(if on { Color::Yellow } else { Color::Green }), if on { "Paused. Running steps wait until /resume." } else { "Work goes on." });
                    }
                    Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
                }
            }
            "/limit" => self.limit(rest).await,
            "/routing" => match self.engine.call("setRouting", vec![json!(rest)]).await {
                Ok(_) => self.say(Style::default().fg(Color::Green), &format!("The brain now picks by {rest}.")),
                Err(_) => self.say(dim(), "Use /routing learned (scores corrected by real results), /routing scores, or /routing rules."),
            },
            "/pin" => {
                let (skill, model) = rest.split_once(' ').map(|(a, b)| (a.trim(), b.trim())).unwrap_or((rest, ""));
                let skill = WHAT.iter().find(|w| w.1 == skill).map(|w| w.0).unwrap_or(skill);
                match self.engine.call("pin", vec![json!(skill), if model.is_empty() { Value::Null } else { json!(model) }]).await {
                    Ok(_) if model.is_empty() => self.say(Style::default().fg(Color::Green), &format!("The brain picks for {} again.", what(skill))),
                    Ok(_) => self.say(Style::default().fg(Color::Green), &format!("{} always goes to {model} now. /pin {skill} to undo.", what(skill))),
                    Err(e) => self.say(Style::default().fg(Color::Red), &format!("{e} Kinds: plan, code, reason, write, fast, vision.")),
                }
            }
            "/offline" => {
                let on = !matches!(rest, "off" | "no" | "false");
                match self.engine.call("setOffline", vec![json!(on)]).await {
                    Ok(_) => self.say(Style::default().fg(Color::Green), if on { "Offline: nothing leaves your network." } else { "Offline mode is off." }),
                    Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
                }
            }
            "/stop" => match &self.running {
                Some(r) => {
                    let _ = self.engine.call("stopRun", vec![json!(r)]).await;
                }
                None => self.say(dim(), "Nothing is running."),
            },
            "/diff" | "/merge" | "/discard" if id.is_none() => self.say(dim(), "Nothing yet: give Ocadox a task first."),
            "/diff" => match self.engine.call("diff", vec![id.unwrap_or_default()]).await {
                Ok(d) => {
                    let t = d["diff"].as_str().unwrap_or("").to_string();
                    self.diff(&t);
                }
                Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
            },
            "/merge" => match self.engine.call("merge", vec![id.unwrap_or_default()]).await {
                Ok(r) if r["ok"] == true => {
                    self.say(Style::default().fg(Color::Green), r["message"].as_str().filter(|m| !m.is_empty()).unwrap_or("Merged into your project."));
                    self.current = None;
                }
                Ok(r) => self.say(Style::default().fg(Color::Red), &format!("Couldn't merge: {}", r["message"].as_str().unwrap_or(""))),
                Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
            },
            "/discard" => {
                let _ = self.engine.call("discard", vec![id.unwrap_or_default()]).await;
                self.say(dim(), "Dropped. The next message starts a new task.");
                self.current = None;
            }
            "/new" => {
                self.current = None;
                self.say(dim(), "The next message starts a new task.");
            }
            c if c.starts_with('/') && LOCAL.iter().all(|(n, _)| *n != c) && !self.commands.iter().any(|(n, _)| n == c) => self.say(Style::default().fg(Color::Red), &format!("No command {c}. Type / to see them.")),
            _ => {
                if self.running.is_some() {
                    // Tell the running task.
                    let r = self.running.clone().unwrap_or_default();
                    let _ = self.engine.call("say", vec![json!(r), json!(text)]).await;
                    self.push(Line::from(vec![Span::styled("you (to the running task) ", dim()), Span::raw(text)]));
                    return;
                }
                let _ = rest;
                self.blank();
                self.push(Line::from(vec![Span::styled("› ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)), Span::styled(text.clone(), Style::default().add_modifier(Modifier::BOLD))]));
                let ask = self.mode == Mode::Ask && !text.starts_with('/');
                let task = format!("{text}{}", line_ranges(&self.ws, &text));
                let follow = (!ask).then(|| self.current.clone()).flatten().filter(|r| r.state() == "done");
                let started = match follow {
                    Some(prev) => self.engine.follow_up(&prev, &task).await,
                    None => self.engine.start_run_opts(
                        &task,
                        ocadox_core::engine::RunOpts {
                            mode: ask.then(|| "ask".to_string()),
                            agent: self.agent.clone(),
                            scope: self.opts.scope.clone().map(|s| vec![s]),
                            quiet: Some(self.opts.quiet),
                            pins: self.pins(),
                            ..Default::default()
                        },
                    ),
                };
                match started {
                    Ok(r) => {
                        self.asking = r.mode == "ask";
                        self.running = Some(r.id.clone());
                        self.doing = "starting".into();
                    }
                    Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
                }
            }
        }
    }

    /// One model for every kind of work this session, if you picked one.
    fn pins(&self) -> std::collections::BTreeMap<String, String> {
        self.model.iter().flat_map(|m| ["plan", "code", "reason", "write", "fast", "vision"].map(|k| (k.to_string(), m.clone()))).collect()
    }

    async fn run_cmd(&mut self, cmd: &str) {
        let keep = self.text();
        self.set_text(cmd);
        self.submit().await;
        self.set_text(&keep);
    }

    async fn next_queued(&mut self) {
        if self.queue.is_empty() || self.running.is_some() {
            return;
        }
        let t = self.queue.remove(0);
        let keep = self.text();
        self.set_text(&t);
        self.submit().await;
        self.set_text(&keep);
    }

    async fn shell(&mut self, cmd: &str) {
        if cmd.is_empty() {
            return;
        }
        self.blank();
        self.push(Line::from(vec![Span::styled("$ ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)), Span::styled(cmd.to_string(), Style::default().add_modifier(Modifier::BOLD))]));
        let argv = ocadox_core::proc::shell(cmd);
        let mut c = tokio::process::Command::new(&argv[0]);
        c.args(&argv[1..]).current_dir(&self.ws);
        match tokio::time::timeout(Duration::from_secs(120), c.output()).await {
            Ok(Ok(o)) => {
                let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
                let lines: Vec<&str> = text.lines().collect();
                let skip = lines.len().saturating_sub(300);
                if skip > 0 {
                    self.say(dim(), &format!("({skip} earlier lines not shown)"));
                }
                for l in &lines[skip..] {
                    self.push(Line::from(l.to_string()));
                }
                if !o.status.success() {
                    self.say(Style::default().fg(Color::Red), &format!("exit {}", o.status.code().unwrap_or(-1)));
                }
            }
            Ok(Err(e)) => self.say(Style::default().fg(Color::Red), &e.to_string()),
            Err(_) => self.say(Style::default().fg(Color::Red), "Stopped after two minutes."),
        }
    }

    async fn open_picker(&mut self, kind: PickKind) {
        let items: Vec<(String, String, String)> = match kind {
            PickKind::Palette => {
                let mut v: Vec<(String, String, String)> = LOCAL.iter().map(|(n, d)| (n.to_string(), d.to_string(), n.to_string())).collect();
                v.extend(self.commands.iter().map(|(n, d)| (n.clone(), d.clone(), format!("{n} "))));
                v
            }
            PickKind::Model => {
                let mut v = vec![("Brain (automatic)".to_string(), "the best model for each part, learned from results".to_string(), String::new())];
                for m in self.snap["models"].as_array().into_iter().flatten().filter(|m| m["enabled"] == true) {
                    let id = m["id"].as_str().unwrap_or("").to_string();
                    v.push((id.clone(), format!("{}{:.1} GB", if m["loaded"] == true { "loaded · " } else { "" }, m["vram"]["total"].as_f64().unwrap_or(0.0)), id));
                }
                v
            }
            PickKind::Agent => {
                let mut v = vec![("Ocadox".to_string(), "no agent: the brain plans and routes the work".to_string(), String::new())];
                if let Ok(a) = self.engine.call("agents", vec![]).await {
                    for x in a.as_array().into_iter().flatten() {
                        let n = x["name"].as_str().unwrap_or("").to_string();
                        v.push((format!("@{n}"), x["description"].as_str().unwrap_or("").to_string(), n));
                    }
                }
                v
            }
            PickKind::Task => {
                let runs = self.engine.runs.lock().unwrap().clone();
                runs.iter().rev().filter(|r| r.mode == "build").take(30).map(|r| (short(&r.task, 60), r.state(), r.id.clone())).collect()
            }
        };
        let title = match kind {
            PickKind::Palette => "Everything you can do",
            PickKind::Model => "Model for this session",
            PickKind::Agent => "Agent or worker for this session",
            PickKind::Task => "Continue an earlier task",
        };
        self.picker = Some(Picker { kind, title: title.into(), items, filter: String::new(), sel: 0 });
    }

    async fn picker_key(&mut self, k: KeyEvent) {
        let Some(p) = self.picker.as_mut() else { return };
        let n = p.shown().len();
        match k.code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Up if n > 0 => p.sel = (p.sel + n - 1) % n,
            KeyCode::Down if n > 0 => p.sel = (p.sel + 1) % n,
            KeyCode::Backspace => {
                p.filter.pop();
                p.sel = 0;
            }
            KeyCode::Char(c) => {
                p.filter.push(c);
                p.sel = 0;
            }
            KeyCode::Enter => {
                let kind = p.kind;
                let pick = p.shown().get(p.sel).map(|i| (i.0.clone(), i.2.clone()));
                self.picker = None;
                let Some((label, value)) = pick else { return };
                match kind {
                    PickKind::Palette => {
                        if value.ends_with(' ') {
                            self.set_text(&value);
                            if !LOCAL.iter().any(|(n, _)| *n == value.trim()) {
                                self.mode = Mode::Do;
                            }
                        } else if ["/limit", "/pin", "/routing", "/offline", "/btw"].contains(&value.as_str()) {
                            self.set_text(&format!("{value} "));
                        } else {
                            self.run_cmd(&value).await;
                        }
                    }
                    PickKind::Model => {
                        self.model = (!value.is_empty()).then_some(value.clone());
                        self.recent.retain(|m| *m != self.model);
                        self.recent.insert(0, self.model.clone());
                        self.say(Style::default().fg(Color::Green), &if value.is_empty() { "The brain picks the model for each part again.".to_string() } else { format!("Everything in this session goes to {value}. Ctrl+X m to change.") });
                    }
                    PickKind::Agent => {
                        self.agent = (!value.is_empty()).then_some(value.clone());
                        if !value.is_empty() {
                            self.mode = Mode::Do;
                            self.current = None;
                        }
                        self.say(Style::default().fg(Color::Green), &if value.is_empty() { "Back to Ocadox itself.".to_string() } else { format!("New tasks go to {label}.") });
                    }
                    PickKind::Task => {
                        let run = self.engine.runs.lock().unwrap().iter().find(|r| r.id == value).cloned();
                        if let Some(r) = run {
                            self.say(Style::default().fg(Color::Green), &format!("Continuing: {}", short(&r.task, 80)));
                            self.mode = Mode::Do;
                            self.current = Some(r);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    async fn key(&mut self, k: KeyEvent) {
        if k.kind != KeyEventKind::Press {
            return;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        if ctrl && matches!(k.code, KeyCode::Char('c') | KeyCode::Char('d')) {
            self.quit = true;
            return;
        }
        if self.picker.is_some() {
            self.picker_key(k).await;
            return;
        }
        if self.leader {
            self.leader = false;
            match k.code {
                KeyCode::Char('m') => self.open_picker(PickKind::Model).await,
                KeyCode::Char('a') => self.open_picker(PickKind::Agent).await,
                KeyCode::Char('l') => self.open_picker(PickKind::Task).await,
                KeyCode::Char('n') => self.run_cmd("/new").await,
                KeyCode::Char('u') => self.run_cmd("/undo").await,
                KeyCode::Char('r') => self.run_cmd("/redo").await,
                KeyCode::Char('e') => self.want_editor = true,
                KeyCode::Char('y') => self.run_cmd("/copy").await,
                KeyCode::Char('b') => self.panel = !self.panel,
                KeyCode::Char('q') => self.quit = true,
                KeyCode::Enter => {
                    let t = self.text().trim().to_string();
                    if !t.is_empty() {
                        self.set_text("");
                        self.say(dim(), &format!("Queued: {}", short(&t, 80)));
                        self.queue.push(t);
                        if self.running.is_none() {
                            self.next_queued().await;
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        if ctrl && k.code == KeyCode::Char('x') {
            self.leader = true;
            return;
        }
        if ctrl && k.code == KeyCode::Char('p') {
            self.open_picker(PickKind::Palette).await;
            return;
        }
        // F2 / Shift+F2: the models picked this session, like OpenCode's recent models.
        if let KeyCode::F(2) = k.code {
            if self.recent.len() < 2 {
                self.say(dim(), "Pick a model with Ctrl+X m first; F2 then switches between the ones you've used (and the brain).");
                return;
            }
            let i = self.recent.iter().position(|m| *m == self.model).unwrap_or(0);
            let n = self.recent.len();
            let j = if k.modifiers.contains(KeyModifiers::SHIFT) { (i + n - 1) % n } else { (i + 1) % n };
            self.model = self.recent[j].clone();
            self.say(Style::default().fg(Color::Green), &match &self.model { Some(m) => format!("Everything in this session goes to {m}."), None => "The brain picks the model for each part again.".into() });
            return;
        }
        if k.code == KeyCode::BackTab {
            self.open_picker(PickKind::Agent).await;
            return;
        }
        // A command is waiting for an answer.
        if let Some((id, cmd)) = self.approval.clone() {
            if let KeyCode::Char(c) = k.code {
                let (ok, always) = match c.to_ascii_lowercase() {
                    'y' => (true, false),
                    'a' => (true, true),
                    'n' => (false, false),
                    _ => return,
                };
                self.engine.approvals.answer(&id, ok, always);
                self.approval = None;
                self.say(dim(), &format!("  {} {}", if ok { "Allowed:" } else { "Refused:" }, short(&cmd, 80)));
            }
            return;
        }
        if !self.pop.is_empty() {
            match k.code {
                KeyCode::Up => {
                    self.pop_sel = (self.pop_sel + self.pop.len() - 1) % self.pop.len();
                    return;
                }
                KeyCode::Down => {
                    self.pop_sel = (self.pop_sel + 1) % self.pop.len();
                    return;
                }
                KeyCode::Tab | KeyCode::Enter => {
                    let exact = self.token().is_some_and(|(_, w)| self.pop.get(self.pop_sel).is_some_and(|p| p.0 == w));
                    if !(exact && k.code == KeyCode::Enter) {
                        self.choose();
                        return;
                    }
                    self.pop.clear();
                }
                KeyCode::Esc => {
                    self.pop.clear();
                    return;
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::Enter if alt => self.insert('\n'),
            KeyCode::Char('j') if ctrl => self.insert('\n'),
            KeyCode::Enter => self.submit().await,
            KeyCode::Tab => self.mode = if self.mode == Mode::Ask { Mode::Do } else { Mode::Ask },
            KeyCode::Esc => {
                if let Some(r) = self.running.clone() {
                    let _ = self.engine.call("stopRun", vec![json!(r)]).await;
                    self.say(Style::default().fg(Color::Yellow), "Stopping…");
                }
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.input.remove(self.cursor);
            }
            KeyCode::Delete if self.cursor < self.input.len() => {
                self.input.remove(self.cursor);
            }
            KeyCode::Left if self.cursor > 0 => self.cursor -= 1,
            KeyCode::Right if self.cursor < self.input.len() => self.cursor += 1,
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.len(),
            KeyCode::PageUp => self.scroll += 10,
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Char('g') if ctrl && alt => self.scroll = 0,
            KeyCode::Char('g') if ctrl => self.scroll = usize::MAX / 2,
            KeyCode::Up if ctrl => self.scroll += 1,
            KeyCode::Down if ctrl => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Up if !self.input.contains(&'\n') && !self.history.is_empty() => {
                let i = self.hist_at.map(|i| i.saturating_sub(1)).unwrap_or(self.history.len() - 1);
                self.hist_at = Some(i);
                let t = self.history[i].clone();
                self.set_text(&t);
            }
            KeyCode::Down if !self.input.contains(&'\n') => {
                if let Some(i) = self.hist_at {
                    if i + 1 < self.history.len() {
                        self.hist_at = Some(i + 1);
                        let t = self.history[i + 1].clone();
                        self.set_text(&t);
                    } else {
                        self.hist_at = None;
                        self.set_text("");
                    }
                }
            }
            KeyCode::Char('b') if ctrl => self.panel = !self.panel,
            KeyCode::Char('u') if ctrl => {
                self.input.drain(..self.cursor);
                self.cursor = 0;
            }
            KeyCode::Char('w') if ctrl => {
                let mut i = self.cursor;
                while i > 0 && self.input[i - 1] == ' ' {
                    i -= 1;
                }
                while i > 0 && self.input[i - 1] != ' ' {
                    i -= 1;
                }
                self.input.drain(i..self.cursor);
                self.cursor = i;
            }
            KeyCode::Char(c) if !ctrl => self.insert(c),
            _ => {}
        }
        self.update_pop();
    }

    fn models(&mut self) {
        self.blank();
        self.push(Line::from(Span::styled("Models", Style::default().add_modifier(Modifier::BOLD))));
        for m in self.snap["models"].as_array().cloned().unwrap_or_default() {
            let (mark, c) = match m["availability"].as_str().unwrap_or("") {
                "ready" => ("✓", Color::Green),
                "no_tools" => ("✗", Color::Red),
                "disabled" => ("–", Color::DarkGray),
                _ => ("·", Color::Yellow),
            };
            let mut best: Vec<(String, f64)> = m["scores"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_f64().unwrap_or(0.0))).collect()).unwrap_or_default();
            best.sort_by(|a, b| b.1.total_cmp(&a.1));
            let best: Vec<String> = best.iter().take(3).map(|(k, v)| format!("{} {v:.0}", what(k))).collect();
            self.push(Line::from(vec![
                Span::styled(format!("  {mark} "), Style::default().fg(c)),
                Span::styled(format!("{:<16}", m["id"].as_str().unwrap_or("")), Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(format!("{:<9}", if m["loaded"] == true { "loaded" } else { m["availability"].as_str().unwrap_or("") }), Style::default().fg(if m["loaded"] == true { Color::Magenta } else { Color::DarkGray })),
                Span::styled(format!("{:>5.1} GB  {}k ctx  ", m["vram"]["total"].as_f64().unwrap_or(0.0), m["ctx"].as_u64().unwrap_or(0) / 1024), dim()),
                Span::raw(best.join(", ")),
            ]));
        }
    }

    fn governor(&mut self) {
        let g = if self.gov.is_null() { self.snap["governor"].clone() } else { self.gov.clone() };
        let l = &g["limits"];
        self.blank();
        self.push(Line::from(Span::styled("The governor", Style::default().add_modifier(Modifier::BOLD))));
        let paused = g["paused"].as_bool().unwrap_or(false);
        self.push(Line::from(if paused { Span::styled(format!("  Paused: {}", g["reasons"].as_array().into_iter().flatten().filter_map(|r| r.as_str()).collect::<Vec<_>>().join(", ")), Style::default().fg(Color::Yellow)) } else { Span::styled("  Work can run.", Style::default().fg(Color::Green)) }));
        let opt = |v: &Value, unit: &str| v.as_f64().map(|x| format!("{x:.0} {unit}")).unwrap_or_else(|| "no limit".into());
        for (name, val) in [("VRAM for models", format!("{:.1} GB", l["vram_budget_gb"].as_f64().unwrap_or(0.0))), ("GPU power", opt(&l["gpu_power_limit_w"], "W")), ("GPU temperature", opt(&l["temp_limit_c"], "°C")), ("CPU", opt(&l["cpu_quota_pct"], "%")), ("RAM", opt(&l["ram_max_gb"], "GB")), ("Tasks at once", l["max_concurrency"].to_string())] {
            self.push(Line::from(vec![Span::styled(format!("  {name:<18}"), dim()), Span::raw(val)]));
        }
        let apps: Vec<&str> = l["pause_when_running"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).collect();
        if !apps.is_empty() {
            self.push(Line::from(vec![Span::styled("  Pauses for        ".to_string(), dim()), Span::raw(apps.join(", "))]));
        }
        self.say(dim(), "  Change one: /limit vram 20, /limit power 300, /limit temp 80, /limit cpu 50, /limit ram 32, /limit runs 1, /limit power off");
    }

    async fn limit(&mut self, rest: &str) {
        let (what, val) = rest.split_once(' ').map(|(a, b)| (a.trim(), b.trim())).unwrap_or((rest, ""));
        let key = match what {
            "vram" => "vram_budget_gb",
            "power" => "gpu_power_limit_w",
            "temp" => "temp_limit_c",
            "cpu" => "cpu_quota_pct",
            "ram" => "ram_max_gb",
            "runs" => "max_concurrency",
            _ => {
                self.say(dim(), "Set one of: vram (GB), power (W), temp (°C), cpu (%), ram (GB), runs. For example /limit temp 80, or /limit temp off.");
                return;
            }
        };
        let v = if val == "off" && !["vram_budget_gb", "max_concurrency"].contains(&key) {
            Value::Null
        } else {
            match val.trim_end_matches(['W', 'w', '%', 'C', 'c', '°']).trim_end_matches("GB").trim().parse::<f64>() {
                Ok(n) if n > 0.0 => if key == "max_concurrency" { json!(n as u64) } else { json!(n) },
                _ => {
                    self.say(dim(), &format!("Give a number, like /limit {what} {}.", match what { "vram" => "20", "power" => "300", "temp" => "80", "cpu" => "50", "ram" => "32", _ => "1" }));
                    return;
                }
            }
        };
        match self.engine.call("setGovernor", vec![json!({ key: v })]).await {
            Ok(g) => {
                self.gov = g;
                self.say(Style::default().fg(Color::Green), &format!("Limit set: {what} {}. It's saved for next time.", if v.is_null() { "off".to_string() } else { val.to_string() }));
            }
            Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
        }
    }

    /// The brain panel: picks, what's loaded, the governor, the models.
    fn panel_lines(&self) -> Vec<Line<'static>> {
        let h = |t: &str| Line::from(Span::styled(t.to_string(), Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)));
        let mut out = vec![h(&format!("Brain · {}", self.snap["routing"].as_str().unwrap_or("learned")))];
        if let Some(m) = &self.model {
            out.push(Line::from(Span::styled(format!("This session: all on {m}"), Style::default().fg(Color::Cyan))));
        }
        if let Some(a) = &self.agent {
            out.push(Line::from(Span::styled(format!("Agent: @{a}"), Style::default().fg(Color::Cyan))));
        }
        let pins = self.snap["pins"].clone();
        for skill in ["plan", "code", "reason", "write", "fast", "vision"] {
            let (model, score) = match self.engine.router.route(skill) {
                Ok(r) => {
                    let score = r.candidates.iter().find(|c| c.model == r.model).map(|c| format!("{:.0}", c.score)).unwrap_or_default();
                    (r.model, score)
                }
                Err(_) => ("none".into(), String::new()),
            };
            let pinned = pins[skill].is_string();
            out.push(Line::from(vec![Span::styled(format!("{:<11}", what(skill)), dim()), Span::styled(model, Style::default().fg(if pinned { Color::Cyan } else { Color::Reset })), Span::styled(if pinned { " pinned".into() } else if score.is_empty() { String::new() } else { format!(" {score}") }, dim())]));
        }
        out.push(Line::default());
        let used = self.snap["vram"]["used"].as_f64().unwrap_or(0.0);
        let budget = self.snap["vram"]["budget"].as_f64().unwrap_or(0.0);
        out.push(h("Loaded"));
        let width = 24usize;
        let fill = if budget > 0.0 { ((used / budget).min(1.0) * width as f64).round() as usize } else { 0 };
        out.push(Line::from(vec![Span::styled("█".repeat(fill), Style::default().fg(Color::Magenta)), Span::styled("░".repeat(width - fill), dim()), Span::styled(format!(" {used:.1}/{budget:.0} GB"), dim())]));
        for m in self.snap["models"].as_array().into_iter().flatten().filter(|m| m["loaded"] == true) {
            out.push(Line::from(vec![Span::styled("● ", Style::default().fg(Color::Magenta)), Span::raw(m["id"].as_str().unwrap_or("").to_string()), Span::styled(format!(" {:.1} GB{}", m["vram"]["total"].as_f64().unwrap_or(0.0), if m["resident_pref"] == true { " kept" } else { "" }), dim())]));
        }
        out.push(Line::default());
        let g = if self.gov.is_null() { self.snap["governor"].clone() } else { self.gov.clone() };
        out.push(h("Governor"));
        if g["paused"].as_bool().unwrap_or(false) {
            out.push(Line::from(Span::styled("⏸ paused", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD))));
            for r in g["reasons"].as_array().into_iter().flatten().filter_map(|r| r.as_str()) {
                out.push(Line::from(Span::styled(format!("  {r}"), Style::default().fg(Color::Yellow))));
            }
        } else {
            out.push(Line::from(Span::styled("▶ running freely", Style::default().fg(Color::Green))));
        }
        let l = &g["limits"];
        let lim = |v: &Value, u: &str| v.as_f64().map(|x| format!("{x:.0}{u}")).unwrap_or_else(|| "—".into());
        out.push(Line::from(Span::styled(format!("VRAM {}  power {}  temp {}", lim(&l["vram_budget_gb"], " GB"), lim(&l["gpu_power_limit_w"], " W"), lim(&l["temp_limit_c"], "°C")), dim())));
        out.push(Line::from(Span::styled(format!("CPU {}  RAM {}  tasks {}", lim(&l["cpu_quota_pct"], "%"), lim(&l["ram_max_gb"], " GB"), l["max_concurrency"]), dim())));
        out.push(Line::default());
        out.push(h("Models"));
        for m in self.snap["models"].as_array().into_iter().flatten().filter(|m| m["enabled"] == true) {
            let (mark, c) = match m["availability"].as_str().unwrap_or("") {
                "ready" => ("✓", Color::Green),
                "no_tools" => ("✗", Color::Red),
                _ => ("·", Color::Yellow),
            };
            out.push(Line::from(vec![Span::styled(format!("{mark} "), Style::default().fg(c)), Span::raw(m["id"].as_str().unwrap_or("").to_string()), Span::styled(if m["loaded"] == true { " ●".to_string() } else { String::new() }, Style::default().fg(Color::Magenta))]));
        }
        if self.snap["offline"] == true {
            out.push(Line::default());
            out.push(Line::from(Span::styled("Offline: nothing leaves your network", Style::default().fg(Color::Cyan))));
        }
        out
    }

    /// The hardware bar: GPU, CPU, RAM and the governor in one line.
    fn hw_line(&self) -> Line<'static> {
        let g = &self.hw["gpu"];
        let mut spans = vec![];
        if g.is_object() {
            spans.push(Span::styled(" GPU ", dim()));
            spans.push(Span::raw(format!("{:.0}%", g["util_pct"].as_f64().unwrap_or(0.0))));
            spans.push(Span::styled(format!(" {:.1}/{:.0} GB", g["vram_used_gb"].as_f64().unwrap_or(0.0), g["vram_total_gb"].as_f64().unwrap_or(0.0)), dim()));
            if let Some(t) = g["temp_c"].as_f64() {
                let hot = self.snap["governor"]["limits"]["temp_limit_c"].as_f64().is_some_and(|l| t >= l - 5.0);
                spans.push(Span::styled(format!(" {t:.0}°C"), Style::default().fg(if hot { Color::Yellow } else { Color::Reset })));
            }
            if let Some(w) = g["power_w"].as_f64() {
                spans.push(Span::styled(format!(" {w:.0} W"), dim()));
            }
        }
        if let Some(c) = self.hw["cpu_load"].as_f64() {
            spans.push(Span::styled("  CPU ", dim()));
            spans.push(Span::raw(format!("{c:.0}%")));
        }
        if let (Some(u), Some(t)) = (self.hw["ram_used_gb"].as_f64(), self.hw["ram_total_gb"].as_f64()) {
            spans.push(Span::styled("  RAM ", dim()));
            spans.push(Span::raw(format!("{u:.0}/{t:.0} GB")));
        }
        let gov = if self.gov.is_null() { &self.snap["governor"] } else { &self.gov };
        if gov["paused"].as_bool().unwrap_or(false) {
            spans.push(Span::styled("  ⏸ paused by the governor", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)));
        }
        Line::from(spans)
    }

    fn insert(&mut self, c: char) {
        self.input.insert(self.cursor, c);
        self.cursor += 1;
    }

    fn draw(&mut self, f: &mut ratatui::Frame) {
        let area = f.area();
        let input_lines = (self.text().lines().count().max(1) + if self.text().ends_with('\n') { 1 } else { 0 }).min(8) as u16;
        let [top, hwbar, main, input, foot] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(3), Constraint::Length(input_lines + 2), Constraint::Length(1)]).areas(area);
        let show_panel = self.panel && area.width >= 90;
        let [body, side] = if show_panel { Layout::horizontal([Constraint::Min(40), Constraint::Length(38)]).areas(main) } else { [main, Rect::default()] };
        f.render_widget(Paragraph::new(self.hw_line()), hwbar);
        if show_panel {
            let block = Block::default().borders(Borders::LEFT).border_style(dim());
            let inner = block.inner(side);
            f.render_widget(block, side);
            let lines: Vec<Line> = self.panel_lines().into_iter().flat_map(|l| wrap(&l, inner.width as usize)).collect();
            f.render_widget(Paragraph::new(lines), Rect { x: inner.x + 1, width: inner.width.saturating_sub(1), ..inner });
        }

        // Top bar: where, what's loaded, what the brain is doing.
        let loaded: Vec<String> = self.engine.scheduler.resident().keys().cloned().collect();
        let spin = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][self.spin % 10];
        let mut bar = vec![Span::styled(" ◆ Ocadox ", Style::default().fg(Color::Black).bg(Color::Magenta).add_modifier(Modifier::BOLD)), Span::styled(format!(" {} ", std::path::Path::new(&self.ws).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()), Style::default().add_modifier(Modifier::BOLD))];
        if self.running.is_some() {
            bar.push(Span::styled(format!(" {spin} {} ", self.doing), Style::default().fg(Color::Yellow)));
        }
        if !show_panel {
            bar.push(Span::styled(format!(" loaded: {} ", if loaded.is_empty() { "nothing".into() } else { loaded.join(", ") }), dim()));
        }
        f.render_widget(Paragraph::new(Line::from(bar)), top);

        // The conversation, newest at the bottom.
        let w = body.width as usize;
        let wrapped: Vec<Line<'static>> = self.lines.iter().flat_map(|l| wrap(l, w)).collect();
        let h = body.height as usize;
        let max_scroll = wrapped.len().saturating_sub(h);
        self.scroll = self.scroll.min(max_scroll);
        let end = wrapped.len() - self.scroll;
        let start = end.saturating_sub(h);
        f.render_widget(Paragraph::new(wrapped[start..end].to_vec()), body);

        // The input.
        let (title, color) = match (self.plan.is_some(), self.approval.is_some(), self.mode) {
            (true, _, _) => (" The plan: Enter to start, or say what to change ".to_string(), Color::Yellow),
            (_, true, _) => (" Allow the command? y / n / a ".to_string(), Color::Yellow),
            (_, _, Mode::Ask) => (" Ask ".to_string(), Color::Cyan),
            (_, _, Mode::Do) => (if self.current.as_ref().is_some_and(|r| r.state() == "done") { " Do (continues the last task) ".to_string() } else { " Do ".to_string() }, Color::Green),
        };
        let title = format!("{title}{}{}{} ", self.agent.as_ref().map(|a| format!("· @{a} ")).unwrap_or_default(), self.model.as_ref().map(|m| format!("· {m} only ")).unwrap_or_else(|| "· brain ".into()), if self.queue.is_empty() { String::new() } else { format!("· {} queued ", self.queue.len()) });
        let block = Block::default().borders(Borders::ALL).border_style(Style::default().fg(color)).title(Span::styled(title, Style::default().fg(color).add_modifier(Modifier::BOLD)));
        let inner = block.inner(input);
        let text = self.text();
        let shown: Vec<Line> = if text.is_empty() {
            vec![Line::from(Span::styled(if self.mode == Mode::Ask { "Ask about this project" } else { "What should Ocadox do? / for commands, @ for files or a worker" }, dim()))]
        } else {
            text.split('\n').map(|l| Line::from(l.to_string())).collect()
        };
        let skip = shown.len().saturating_sub(inner.height as usize);
        f.render_widget(Paragraph::new(shown[skip..].to_vec()).block(block), input);
        // Cursor.
        let before: String = self.input[..self.cursor].iter().collect();
        let row = before.matches('\n').count().saturating_sub(skip) as u16;
        let col = before.rsplit('\n').next().map(|l| l.chars().count()).unwrap_or(0) as u16;
        f.set_cursor_position((inner.x + col.min(inner.width.saturating_sub(1)), inner.y + row.min(inner.height.saturating_sub(1))));

        // Suggestions above the input.
        if !self.pop.is_empty() {
            let hgt = self.pop.len() as u16 + 2;
            let r = Rect { x: input.x, y: input.y.saturating_sub(hgt), width: input.width.min(80), height: hgt };
            let items: Vec<ListItem> = self.pop.iter().map(|(n, d)| ListItem::new(Line::from(vec![Span::styled(format!("{n:<18}"), Style::default().add_modifier(Modifier::BOLD)), Span::styled(short(d, 56), dim())]))).collect();
            let mut st = ListState::default();
            st.select(Some(self.pop_sel));
            f.render_widget(Clear, r);
            f.render_stateful_widget(List::new(items).block(Block::default().borders(Borders::ALL)).highlight_style(Style::default().bg(Color::DarkGray)), r, &mut st);
        }

        if let Some(p) = &self.picker {
            let shown = p.shown();
            let w = area.width.clamp(30, 90);
            let hgt = (shown.len().min(16) as u16 + 4).min(area.height.saturating_sub(2));
            let r = Rect { x: area.x + (area.width - w) / 2, y: area.y + area.height.saturating_sub(hgt) / 3, width: w, height: hgt };
            f.render_widget(Clear, r);
            let block = Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::Magenta)).title(Span::styled(format!(" {} ", p.title), Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)));
            let inner = block.inner(r);
            f.render_widget(block, r);
            f.render_widget(Paragraph::new(Line::from(vec![Span::styled("› ", Style::default().fg(Color::Magenta)), Span::raw(p.filter.clone()), Span::styled(if p.filter.is_empty() { "type to filter" } else { "" }, dim())])), Rect { height: 1, ..inner });
            let items: Vec<ListItem> = shown.iter().map(|(l, d, _)| ListItem::new(Line::from(vec![Span::styled(format!("{l:<22}"), Style::default().add_modifier(Modifier::BOLD)), Span::styled(short(d, (w as usize).saturating_sub(28)), dim())]))).collect();
            let mut st = ListState::default();
            st.select(Some(p.sel));
            f.render_stateful_widget(List::new(items).highlight_style(Style::default().bg(Color::DarkGray)), Rect { y: inner.y + 1, height: inner.height.saturating_sub(1), ..inner }, &mut st);
        }
        let hints = if self.leader {
            "Ctrl+X then: m model · a agent · l earlier tasks · n new · u undo · r redo · e editor · y copy · b panel · Enter queue · q quit"
        } else if self.running.is_some() { "Esc stop · type to tell the task something · Ctrl+X Enter queue · PgUp/PgDn scroll · Ctrl+C quit" } else { "Enter send · Tab Ask/Do · Ctrl+P everything · Ctrl+X shortcuts · / commands · @ files · ! shell · Ctrl+C quit" };
        f.render_widget(Paragraph::new(Line::from(Span::styled(format!(" {hints}"), dim()))), foot);
    }
}

/// Put the terminal back the way it was.
fn restore() {
    let _ = terminal::disable_raw_mode();
    let _ = execute!(std::io::stdout(), terminal::LeaveAlternateScreen, event::DisableBracketedPaste, ratatui::crossterm::cursor::Show);
}

pub async fn run(engine: Arc<Engine>, opts: Opts) -> anyhow::Result<()> {
    let ws = engine.cfg.read().unwrap().workspace.clone();
    let commands: Vec<(String, String)> = engine.call("commands", vec![]).await.ok().and_then(|v| v.as_array().cloned()).unwrap_or_default().iter().map(|c| (format!("/{}", c["name"].as_str().unwrap_or("")), c["summary"].as_str().unwrap_or("").to_string())).collect();
    let mut rx = engine.bus.subscribe();
    engine.start();

    terminal::enable_raw_mode()?;
    execute!(std::io::stdout(), terminal::EnterAlternateScreen)?;
    // Pasting several lines at once; older Windows consoles can't, which is fine.
    let _ = execute!(std::io::stdout(), event::EnableBracketedPaste);
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        restore();
        hook(p);
    }));
    let mut term = ratatui::Terminal::new(ratatui::backend::CrosstermBackend::new(std::io::stdout()))?;

    // Keys come from a thread (reading the terminal blocks).
    let (tx, mut keys) = tokio::sync::mpsc::unbounded_channel::<Event>();
    std::thread::spawn(move || {
        while let Ok(e) = event::read() {
            if tx.send(e).is_err() {
                break;
            }
        }
    });

    let mut app = App { engine: engine.clone(), opts, ws: ws.clone(), lines: vec![], input: vec![], cursor: 0, mode: Mode::Ask, current: None, running: None, approval: None, plan: None, scroll: 0, history: vec![], hist_at: None, pop: vec![], pop_sel: 0, files: None, commands, doing: String::new(), asking: false, spin: 0, hw: Value::Null, gov: Value::Null, snap: Value::Null, panel: true, ticks: 0, leader: false, picker: None, model: None, recent: vec![None], agent: None, queue: vec![], last_answer: String::new(), want_editor: false, queue_due: false, quit: false };
    app.agent = app.opts.agent.clone();
    app.push(Line::from(vec![Span::styled("Ocadox ", Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)), Span::styled(format!("in {ws}. Your own models, picked by the brain for each part."), dim())]));
    app.say(dim(), HELP);
    let mut tick = tokio::time::interval(Duration::from_millis(120));
    let result: anyhow::Result<()> = async {
        loop {
            if app.queue_due {
                app.queue_due = false;
                app.next_queued().await;
            }
            if app.want_editor {
                app.want_editor = false;
                // Write the message in $VISUAL / $EDITOR, then come back to it.
                let f = std::env::temp_dir().join(format!("ocadox-message-{}.md", std::process::id()));
                let _ = std::fs::write(&f, app.text());
                restore();
                let ed = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| if cfg!(windows) { "notepad".into() } else { "nano".into() });
                let mut parts = ed.split_whitespace();
                let prog = parts.next().unwrap_or("nano").to_string();
                let ok = std::process::Command::new(&prog).args(parts).arg(&f).status().map(|s| s.success()).unwrap_or(false);
                terminal::enable_raw_mode()?;
                execute!(std::io::stdout(), terminal::EnterAlternateScreen)?;
                let _ = execute!(std::io::stdout(), event::EnableBracketedPaste);
                term.clear()?;
                if ok {
                    let t = std::fs::read_to_string(&f).unwrap_or_default();
                    app.set_text(t.trim_end());
                } else {
                    app.say(Style::default().fg(Color::Red), &format!("Couldn't open {prog}. Set VISUAL or EDITOR to your editor."));
                }
                let _ = std::fs::remove_file(&f);
            }
            term.draw(|f| app.draw(f))?;
            if app.quit {
                break;
            }
            tokio::select! {
                Some(ev) = keys.recv() => match ev {
                    Event::Key(k) => app.key(k).await,
                    Event::Paste(t) => {
                        for c in t.replace("\r\n", "\n").chars() {
                            app.insert(c);
                        }
                    }
                    _ => {}
                },
                e = rx.recv() => match e {
                    Ok(e) => {
                        app.on_event(&e);
                        // Take whatever else is waiting before drawing again.
                        while let Ok(e) = rx.try_recv() {
                            app.on_event(&e);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                },
                _ = tick.tick() => {
                    if app.running.is_some() {
                        app.spin += 1;
                    }
                    app.ticks += 1;
                    if app.ticks % 16 == 1 {
                        if let Ok(s) = app.engine.call("state", vec![]).await {
                            if app.gov.is_null() || !s["governor"].is_null() {
                                app.gov = s["governor"].clone();
                            }
                            app.snap = s;
                        }
                    }
                }
            }
        }
        Ok(())
    }
    .await;
    restore();
    if let Some(b) = app.current.as_ref().filter(|r| r.state() != "merged" && r.state() != "discarded").and_then(|r| r.sandbox.branch()) {
        println!("The last task's changes are on branch {b}.");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_ranges_go_along() {
        let d = std::env::temp_dir().join(format!("ocadox-tui-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.rs"), "one\ntwo\nthree\nfour\n").unwrap();
        let x = line_ranges(&d.to_string_lossy(), "fix @a.rs#2-3 please");
        assert!(x.contains("Lines 2-3 of a.rs") && x.contains("two\nthree") && !x.contains("four"), "{x}");
        assert_eq!(line_ranges(&d.to_string_lossy(), "fix @a.rs please"), "");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn wraps_at_spaces_and_keeps_styles() {
        let l = Line::from(vec![Span::styled("hello ", Style::default().fg(Color::Red)), Span::raw("wonderful world of terminals")]);
        let w = wrap(&l, 14);
        let text: Vec<String> = w.iter().map(|l| l.spans.iter().map(|s| s.content.to_string()).collect()).collect();
        assert_eq!(text, vec!["hello ", "wonderful ", "world of ", "terminals"]);
        assert_eq!(w[0].spans[0].style.fg, Some(Color::Red));
        // A word longer than the width is cut.
        assert_eq!(wrap(&Line::from("abcdefghijklmnopqrstuvwxyz"), 10).len(), 3);
    }
}
