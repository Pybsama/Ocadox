//! `lobe chat` as a full-screen terminal app: the conversation scrolls above,
//! you type below, and a bar at the top shows what's loaded on the GPU and
//! what the brain is doing. Each step shows which of your models took it and
//! why; tool calls, checks and answers stream in as they happen. Ask or Do
//! (Tab), / for commands, @ for files, y/n for commands that need approval.

use lobe_core::engine::Engine;
use lobe_core::run::Run;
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
    ("/clear", "clear the screen"),
    ("/help", "keys and commands"),
    ("/quit", "leave (changes not merged stay on their branch)"),
];

const HELP: &str = "Enter sends. Alt+Enter or Ctrl+J for a new line. Tab switches Ask and Do. \
Esc stops a running task. PgUp/PgDn scroll. Up/Down for earlier messages. Ctrl+C quits.\n\
In Do, each message continues the last task until you /merge or /discard it. \
/ opens commands (/image, /music, your own), @ adds a file, @ada gives the job to a worker.";

fn dim() -> Style {
    Style::default().fg(Color::DarkGray)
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
                let workers = lobe_core::workers::names(&self.engine);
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
                let p = lobe_core::keep::plan(&self.engine);
                let ids: Vec<String> = p["keep"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(String::from)).collect();
                match lobe_core::keep::apply(&self.engine, &ids).await {
                    Ok(r) => self.say(Style::default().fg(Color::Green), &format!("Keeping loaded: {} ({} of {} GB).", ids.join(", "), r["gb"], r["budget"])),
                    Err(e) => self.say(Style::default().fg(Color::Red), &e.to_string()),
                }
            }
            "/stop" => match &self.running {
                Some(r) => {
                    let _ = self.engine.call("stopRun", vec![json!(r)]).await;
                }
                None => self.say(dim(), "Nothing is running."),
            },
            "/diff" | "/merge" | "/discard" if id.is_none() => self.say(dim(), "Nothing yet: give Lobe a task first."),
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
                let follow = (!ask).then(|| self.current.clone()).flatten().filter(|r| r.state() == "done");
                let started = match follow {
                    Some(prev) => self.engine.follow_up(&prev, &text).await,
                    None => self.engine.start_run_opts(
                        &text,
                        lobe_core::engine::RunOpts {
                            mode: ask.then(|| "ask".to_string()),
                            agent: self.opts.agent.clone(),
                            scope: self.opts.scope.clone().map(|s| vec![s]),
                            quiet: Some(self.opts.quiet),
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

    async fn key(&mut self, k: KeyEvent) {
        if k.kind != KeyEventKind::Press {
            return;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        if ctrl && k.code == KeyCode::Char('c') {
            self.quit = true;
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
                    self.choose();
                    return;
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

    fn insert(&mut self, c: char) {
        self.input.insert(self.cursor, c);
        self.cursor += 1;
    }

    fn draw(&mut self, f: &mut ratatui::Frame) {
        let area = f.area();
        let input_lines = (self.text().lines().count().max(1) + if self.text().ends_with('\n') { 1 } else { 0 }).min(8) as u16;
        let [top, body, input, foot] = Layout::vertical([Constraint::Length(1), Constraint::Min(3), Constraint::Length(input_lines + 2), Constraint::Length(1)]).areas(area);

        // Top bar: where, what's loaded, what the brain is doing.
        let loaded: Vec<String> = self.engine.scheduler.resident().keys().cloned().collect();
        let spin = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][self.spin % 10];
        let mut bar = vec![Span::styled(" ◆ Lobe ", Style::default().fg(Color::Black).bg(Color::Magenta).add_modifier(Modifier::BOLD)), Span::styled(format!(" {} ", std::path::Path::new(&self.ws).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()), Style::default().add_modifier(Modifier::BOLD))];
        if self.running.is_some() {
            bar.push(Span::styled(format!(" {spin} {} ", self.doing), Style::default().fg(Color::Yellow)));
        }
        bar.push(Span::styled(format!(" loaded: {} ", if loaded.is_empty() { "nothing".into() } else { loaded.join(", ") }), dim()));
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
        let block = Block::default().borders(Borders::ALL).border_style(Style::default().fg(color)).title(Span::styled(title, Style::default().fg(color).add_modifier(Modifier::BOLD)));
        let inner = block.inner(input);
        let text = self.text();
        let shown: Vec<Line> = if text.is_empty() {
            vec![Line::from(Span::styled(if self.mode == Mode::Ask { "Ask about this project" } else { "What should Lobe do? / for commands, @ for files or a worker" }, dim()))]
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

        let hints = if self.running.is_some() { "Esc stop · type to tell the task something · PgUp/PgDn scroll · Ctrl+C quit" } else { "Enter send · Tab Ask/Do · Alt+Enter new line · / commands · @ files · PgUp/PgDn scroll · Ctrl+C quit" };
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

    let mut app = App { engine: engine.clone(), opts, ws: ws.clone(), lines: vec![], input: vec![], cursor: 0, mode: Mode::Ask, current: None, running: None, approval: None, plan: None, scroll: 0, history: vec![], hist_at: None, pop: vec![], pop_sel: 0, files: None, commands, doing: String::new(), asking: false, spin: 0, quit: false };
    app.push(Line::from(vec![Span::styled("Lobe ", Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)), Span::styled(format!("in {ws}. Your own models, picked by the brain for each part."), dim())]));
    app.say(dim(), HELP);
    let mut tick = tokio::time::interval(Duration::from_millis(120));
    let result: anyhow::Result<()> = async {
        loop {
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
