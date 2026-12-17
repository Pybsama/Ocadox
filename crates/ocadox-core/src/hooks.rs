//! Your own commands at fixed points of a run, and reusable task templates.
//!
//! Hooks (in `ocadox.config.json` under `hooks`):
//!   after_edit      after a model writes or edits a file ({file})
//!   after_step      after each finished step, before its checkpoint
//!   before_command  before any command a model runs ({command}); a non-zero
//!                   exit blocks it and the output tells the model why
//!   after_run       when a run ends ({state}, {branch})
//!
//! Slash commands: `/name more words` at the start of a task expands to the
//! template in `.ocadox/commands/name.md` (or `.claude/commands/name.md`, so
//! existing ones work), with `$ARGUMENTS` replaced by the words after the
//! name. An optional first line `mode: ask` makes it a question. A few are
//! built in: /review, /explain, /tests, /fix, /docs.

use crate::engine::Engine;
use crate::run::Run;
use crate::sandbox::Sandbox;
use serde_json::{json, Value};
use std::path::PathBuf;

fn powershell() -> bool {
    crate::proc::shell("").first().map(|s| s.contains("powershell")).unwrap_or(false)
}

/// Quote a value for the shell hooks run in.
pub fn quote(s: &str) -> String {
    if powershell() {
        format!("'{}'", s.replace('\'', "''"))
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), &quote(v));
    }
    out
}

/// Run hooks; returns the output of any that failed.
async fn run_hooks(engine: &Engine, sandbox: &Sandbox, run_id: &str, point: &str, hooks: &[String], vars: &[(&str, &str)]) -> Vec<String> {
    let mut failed = vec![];
    for h in hooks {
        let cmd = fill(h, vars);
        let (r, _) = sandbox.command(&cmd, 120, true).await;
        engine.bus.emit(json!({"type": "hook", "runId": run_id, "point": point, "command": cmd, "ok": r.code == 0}));
        if r.code != 0 {
            let out = format!("{}{}", r.out, r.err);
            let tail: String = out.chars().rev().take(1200).collect::<Vec<_>>().into_iter().rev().collect();
            failed.push(format!("`{cmd}` exited {}:\n{}", r.code, tail.trim()));
        }
    }
    failed
}

pub async fn after_edit(engine: &Engine, run: &Run, file: &str) -> Option<String> {
    let hooks = engine.cfg.read().unwrap().hooks.after_edit.clone();
    if hooks.is_empty() {
        return None;
    }
    let failed = run_hooks(engine, &run.sandbox, &run.id, "after_edit", &hooks, &[("file", file)]).await;
    (!failed.is_empty()).then(|| format!("A project hook failed after this edit:\n{}", failed.join("\n")))
}

pub async fn after_step(engine: &Engine, run: &Run, files: &[String]) {
    let hooks = engine.cfg.read().unwrap().hooks.after_step.clone();
    if hooks.is_empty() {
        return;
    }
    let joined = files.join(" ");
    for f in run_hooks(engine, &run.sandbox, &run.id, "after_step", &hooks, &[("files", &joined)]).await {
        run.board.lock().unwrap().note(&format!("A project hook failed after a step: {f}"));
    }
}

/// None to go ahead, or why the command was blocked.
pub async fn before_command(engine: &Engine, run: &Run, command: &str) -> Option<String> {
    let hooks = engine.cfg.read().unwrap().hooks.before_command.clone();
    if hooks.is_empty() {
        return None;
    }
    let failed = run_hooks(engine, &run.sandbox, &run.id, "before_command", &hooks, &[("command", command)]).await;
    (!failed.is_empty()).then(|| format!("A project hook blocked this command:\n{}", failed.join("\n")))
}

pub async fn after_run(engine: &Engine, run: &Run, state: &str) {
    let hooks = engine.cfg.read().unwrap().hooks.after_run.clone();
    if hooks.is_empty() {
        return;
    }
    let branch = run.sandbox.branch().unwrap_or_default();
    run_hooks(engine, &run.sandbox, &run.id, "after_run", &hooks, &[("state", state), ("branch", &branch)]).await;
}

// ---- slash commands -----------------------------------------------------------

/// Making commands: one step of quick work (or writing), straight to the tool.
const MAKE: &str = "If the tool for this isn't in your tool list, it isn't set up yet: say so and say where to set it up (Improve > Images, video and audio in the app, or the ocadox media / ocadox audio commands), and make nothing. Otherwise make it in one go, don't change any other file, and finish by saying where you saved it.";

const BUILTIN: [(&str, &str, &str); 13] = [
    ("image", "make:fast", "Make an image with the make_image tool: $ARGUMENTS\n\nTurn that into a detailed image prompt (subject, style, lighting, composition, colours). Use the quality preset only if I asked for quality or wrote --quality. Save it as a .png under media/, named after the subject in a few words."),
    ("video", "make:fast", "Make a short video with the make_video tool: $ARGUMENTS\n\nTurn that into a detailed video prompt (subject, motion, camera, style). Use the quality preset only if I asked for quality or wrote --quality. Save it as a .webm under media/, named after the subject in a few words."),
    ("paint", "make:fast", "Paint a picture with the paint tool (my own art engine, no AI): $ARGUMENTS\n\nIf I named a style, a seed or a photo, use it. Save it as a .png under media/, named after what it is."),
    ("promo", "make:fast", "Make promotional art with the promo tool: $ARGUMENTS\n\nThe first word may be the layout (thumbnail, square, portrait, story, banner or poster; thumbnail if not given). Use a short bold headline from what I wrote, and a subtitle or call to action if I gave one. Save it as a .png under marketing/, named after the headline."),
    ("voice", "make:fast", "Make a spoken voice line with the speak tool: $ARGUMENTS\n\nIf it's written as \"who or what voice: the line\", the part before the colon describes the voice and the part after is what is said. If I named a clip to sound like, use it as like. Save it as a .wav under audio/voice/, named after the line in a few words."),
    ("music", "make:fast", "Make music with the make_music tool: $ARGUMENTS\n\nTurn that into a music prompt (genre, mood, instruments, tempo). Use the length I gave, 60 seconds if none. Only add lyrics if I asked for a song or gave words, with [verse] and [chorus] tags. Save it as an .mp3 under audio/music/, named after it in a few words."),
    ("sound", "make:fast", "Make a game sound effect with the make_sound tool: $ARGUMENTS\n\nPick the kind that matches (coin, jump, laser, explosion, hit, powerup, blip or click). If I asked for several, make that many with different seeds. Save them as .wav under audio/sfx/, named after the kind (and seed when there are several)."),
    ("book", "make:write", "Write the next chapter of the book in this project. Read outline.md and the last chapter first (chapters/), follow the outline and keep the voice, characters and facts consistent. $ARGUMENTS\n\nSave it as the next numbered file in chapters/, and finish with one line on what happens in it."),
    ("review", "ask", "Review the changes on this branch that aren't on the main branch yet (use git log and git diff to find them). Point out bugs, risky changes, missing tests and anything that doesn't match the project's conventions, most serious first, with file and line. $ARGUMENTS"),
    ("explain", "ask", "Explain $ARGUMENTS: what it does, how it fits into the rest of the project, and anything surprising about it."),
    ("tests", "build", "Write tests for $ARGUMENTS, following the project's existing test style and location, and make sure they pass."),
    ("fix", "build", "Run the project's tests and checks, then fix whatever fails. $ARGUMENTS"),
    ("docs", "build", "Update the documentation (README, doc comments) so it matches what the code does now. $ARGUMENTS"),
];

pub struct Command {
    pub name: String,
    pub mode: String,
    pub template: String,
    pub source: String,
}

fn dirs(engine: &Engine) -> Vec<PathBuf> {
    let cfg = engine.cfg.read().unwrap();
    let ws = PathBuf::from(&cfg.workspace);
    // Yours in the project first, then your personal ones (also Claude Code's).
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    let mut d = vec![cfg.state_dir().join("commands"), ws.join(".claude").join("commands")];
    if let Some(h) = home {
        d.push(h.join(".ocadox").join("commands"));
        d.push(h.join(".claude").join("commands"));
    }
    d
}

/// All commands: yours first (they override built-ins with the same name).
pub fn commands(engine: &Engine) -> Vec<Command> {
    let mut out: Vec<Command> = vec![];
    for d in dirs(engine) {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut files: Vec<_> = rd.flatten().filter(|e| e.path().extension().map(|x| x == "md").unwrap_or(false)).collect();
        files.sort_by_key(|e| e.file_name());
        for e in files {
            let name = e.path().file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
            if name.is_empty() || out.iter().any(|c| c.name == name) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
            let (mode, body) = parse_template(&text);
            out.push(Command { name, mode, template: body, source: e.path().to_string_lossy().into_owned() });
        }
    }
    for (n, m, t) in BUILTIN {
        if !out.iter().any(|c| c.name == n) {
            out.push(Command { name: n.into(), mode: m.into(), template: t.into(), source: "built in".into() });
        }
    }
    out
}

/// Templates may start with YAML-style front matter or a bare `mode: ask` line.
fn parse_template(text: &str) -> (String, String) {
    let mut mode = "build".to_string();
    let mut body = text.trim_start();
    if let Some(rest) = body.strip_prefix("---") {
        if let Some((front, after)) = rest.split_once("\n---") {
            for l in front.lines() {
                if let Some(v) = l.trim().strip_prefix("mode:") {
                    mode = v.trim().to_lowercase();
                }
            }
            body = after.trim_start_matches(['\r', '\n']);
        }
    } else if let Some(first) = body.lines().next() {
        if let Some(v) = first.trim().strip_prefix("mode:") {
            mode = v.trim().to_lowercase();
            body = body[first.len()..].trim_start();
        }
    }
    if mode != "ask" {
        mode = "build".into();
    }
    (mode, body.trim().to_string())
}

/// "/tests the cart module" → (task, mode). None if it isn't a known command.
pub fn expand(engine: &Engine, task: &str) -> Option<(String, String)> {
    let t = task.trim_start();
    let rest = t.strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let name = name.to_lowercase();
    let c = commands(engine).into_iter().find(|c| c.name == name)?;
    let args = args.trim();
    let mut out = if c.template.contains("$ARGUMENTS") { c.template.replace("$ARGUMENTS", args) } else if args.is_empty() { c.template.clone() } else { format!("{}\n\n{args}", c.template) };
    out = out.trim().to_string();
    if c.mode.starts_with("make:") {
        if args.is_empty() {
            out = format!("{out}\n\n(Nothing was described, so make something fitting for this project.)");
        }
        out = format!("{out}\n\n{MAKE}");
    }
    Some((out, c.mode))
}

pub fn list(engine: &Engine) -> Value {
    json!(commands(engine)
        .iter()
        .map(|c| json!({"name": c.name, "mode": c.mode, "source": c.source, "summary": c.template.lines().next().unwrap_or("").chars().take(120).collect::<String>()}))
        .collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates() {
        assert_eq!(parse_template("mode: ask\nWhat is $ARGUMENTS?").0, "ask");
        let (m, b) = parse_template("---\ndescription: x\nmode: build\n---\nDo $ARGUMENTS\n");
        assert_eq!((m.as_str(), b.as_str()), ("build", "Do $ARGUMENTS"));
        assert_eq!(parse_template("Plain body").0, "build");
    }

    #[test]
    fn quoting() {
        if !powershell() {
            assert_eq!(fill("fmt {file}", &[("file", "a b's.rs")]), r"fmt 'a b'\''s.rs'");
        }
    }
}
