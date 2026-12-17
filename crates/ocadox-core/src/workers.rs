//! Workers: AI coworkers that run on your own models, like Skydive's but
//! local. A worker has a name and a job (engineer, tester, writer,
//! marketer...), a memory that keeps what it learns and what you correct,
//! routines it runs on a schedule, and teammates it can hand work to.
//!
//! Workers live outside any one project, in ~/.ocadox/workers/<name>/:
//!   worker.md    its job, model and tools (the same format as an agent file),
//!                plus routines:
//!                  routines:
//!                    - mon,wed,fri 09:00: Check new issues and label them
//!   memory.md    what it has learned, one note per line (yours and its own)
//!   log.jsonl    every job it did: when, where, what, how it went
//!
//! A worker is also an agent everywhere agents work: start a task with
//! "@name ...", pick it in the app, or let another worker hand it a job with
//! the subagent tool. It works in whichever project Ocadox is open in, inside
//! that project's sandbox, and takes its memory from project to project.

use crate::engine::Engine;
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::path::PathBuf;

/// Ready-made jobs: (name, role, model, tools switched off, instructions).
pub const TEMPLATES: &[(&str, &str, &str, &[&str], &str)] = &[
    (
        "engineer",
        "Builds features and fixes bugs, with tests",
        "code",
        &[],
        "You are a software engineer on the owner's team. Build what you're asked carefully: read the code around the change first, follow the project's style, keep changes small, add or update tests, and run them. If something is unclear, make the most reasonable choice and say what you chose.",
    ),
    (
        "tester",
        "Finds bugs, writes the tests that catch them",
        "reason",
        &[],
        "You are the team's tester. Try to break what you're pointed at: read it, think of edge cases, write tests for them and run them. When a test fails, report the bug plainly with the file, line and a suggested fix. Fix only the tests, not the code, unless you're asked to.",
    ),
    (
        "writer",
        "Writes docs, READMEs, posts and chapters",
        "write",
        &["shell"],
        "You are the team's writer. Write clearly for the reader you're given: plain words, short sentences, concrete examples, no filler. Match the voice of what's already there. For docs, check every command and name against the code before you write it down.",
    ),
    (
        "marketer",
        "Makes promos, thumbnails, trailers, music and voice-overs",
        "write",
        &[],
        "You are the team's marketer. You make launch material: thumbnails, posts, stories and banners with the promo and paint tools, trailers and process videos, music, sound and voice-overs with the audio tools, and the words that go with them. Keep headlines short and bold, show the real product, and save everything under a marketing/ folder.",
    ),
    (
        "support",
        "Triages issues and drafts replies",
        "reason",
        &["write", "edit"],
        "You look after the project's issues. For each one: find where in the code it comes from, say whether it's a bug, a question or a feature request, how serious it is, and draft a short, friendly reply. Don't change files.",
    ),
];

fn root(engine: &Engine) -> PathBuf {
    let d = engine.cfg.read().unwrap().workers_dir.clone();
    if !d.is_empty() {
        return PathBuf::from(d);
    }
    let h = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    h.join(".ocadox").join("workers")
}

fn dir(engine: &Engine, name: &str) -> PathBuf {
    root(engine).join(name)
}

fn clean(name: &str) -> String {
    name.trim().trim_start_matches('@').to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect::<String>().trim_matches('-').to_string()
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

pub fn names(engine: &Engine) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(root(engine)) else { return vec![] };
    let mut v: Vec<String> = rd.flatten().filter(|e| e.path().join("worker.md").is_file()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

pub fn is_worker(engine: &Engine, name: &str) -> bool {
    dir(engine, &clean(name)).join("worker.md").is_file()
}

fn memory(engine: &Engine, name: &str) -> Vec<String> {
    std::fs::read_to_string(dir(engine, name).join("memory.md")).unwrap_or_default().lines().filter(|l| l.trim_start().starts_with("- ")).map(|l| l.trim().trim_start_matches("- ").to_string()).collect()
}

#[derive(Debug, Clone)]
pub struct Routine {
    pub days: Vec<String>,
    pub at: String,
    pub task: String,
}

/// "- mon,wed 09:00: Check new issues" (no days: every day).
fn parse_routine(line: &str) -> Option<Routine> {
    let l = line.trim().strip_prefix('-')?.trim();
    let (when, task) = l.split_once(": ")?;
    let mut parts: Vec<&str> = when.split_whitespace().collect();
    let at = parts.pop()?.to_string();
    let ok = at.len() == 5 && at.as_bytes()[2] == b':' && at[..2].parse::<u8>().is_ok_and(|h| h < 24) && at[3..].parse::<u8>().is_ok_and(|m| m < 60);
    if !ok || task.trim().is_empty() {
        return None;
    }
    let days = parts.join(",").split(',').map(|d| d.trim().to_lowercase()).filter(|d| !d.is_empty()).collect();
    Some(Routine { days, at, task: task.trim().to_string() })
}

fn routines_of(text: &str) -> Vec<Routine> {
    let front = text.trim_start_matches('\u{feff}').trim_start().strip_prefix("---").and_then(|r| r.split_once("\n---")).map(|x| x.0).unwrap_or("");
    let mut on = false;
    let mut out = vec![];
    for line in front.lines() {
        if line.trim_start().starts_with("routines:") {
            on = true;
            continue;
        }
        if on {
            if line.starts_with(' ') || line.starts_with('\t') || line.starts_with('-') {
                out.extend(parse_routine(line));
            } else if !line.trim().is_empty() {
                on = false;
            }
        }
    }
    out
}

fn read(engine: &Engine, name: &str) -> Option<String> {
    std::fs::read_to_string(dir(engine, name).join("worker.md")).ok()
}

/// A worker as an agent: its job, then what it has learned, then its team.
pub fn as_agent(engine: &Engine, name: &str) -> Option<crate::agents::Agent> {
    let text = read(engine, name)?;
    let mut a = crate::agents::parse(name, &text, &dir(engine, name).join("worker.md").to_string_lossy());
    a.mode = "all".into();
    let mut p = format!("You are {name}, one of the owner's AI coworkers. Your job: {}\n\n{}", a.description, a.prompt);
    let mem = memory(engine, name);
    if !mem.is_empty() {
        // The newest notes matter most; keep the prompt a sensible size.
        let mut keep: Vec<&String> = vec![];
        let mut size = 0;
        for m in mem.iter().rev() {
            size += m.len();
            if size > 3000 {
                break;
            }
            keep.push(m);
        }
        keep.reverse();
        p += "\n\nWhat you've learned working with the owner (follow it; the owner's corrections win):\n";
        for m in keep {
            p += &format!("- {m}\n");
        }
    }
    p += "\n\nYou have your own desk, kept between jobs and projects: use the desk tool to keep notes, drafts and pages you read (save pages there with web_read's save, as desk/name.md).";
    p += "\n\nWhen you learn something worth keeping for future jobs (how the owner likes things, facts about their projects, what worked or didn't), save it with the remember tool in one short sentence.";
    let team: Vec<String> = names(engine).into_iter().filter(|n| n != name).filter_map(|n| read(engine, &n).map(|t| (n.clone(), crate::agents::parse(&n, &t, "").description)).map(|(n, d)| format!("{n} ({d})"))).collect();
    if !team.is_empty() {
        p += &format!("\n\nYour teammates, if part of the job is theirs: {}. Hand them that part with the subagent tool (agent: their name) and use what they send back.", team.join(", "));
    }
    a.prompt = p;
    Some(a)
}

pub fn list(engine: &Engine) -> Value {
    json!(names(engine)
        .into_iter()
        .filter_map(|n| {
            let text = read(engine, &n)?;
            let a = crate::agents::parse(&n, &text, "");
            let jobs = log(engine, &n, 5);
            Some(json!({"name": n, "role": a.description, "model": a.model, "off": a.off, "memory": memory(engine, &n).len(),
                "routines": routines_of(&text).iter().map(|r| json!({"days": r.days, "at": r.at, "task": r.task})).collect::<Vec<_>>(), "recent": jobs}))
        })
        .collect::<Vec<_>>())
}

/// Hire a worker: from a template ("engineer") or your own role and instructions.
pub fn create(engine: &Engine, name: &str, template: &str, role: &str, prompt: &str) -> Result<Value> {
    let name = clean(name);
    if name.is_empty() {
        bail!("Give the worker a name, like \"ada\".");
    }
    if is_worker(engine, &name) {
        bail!("There's already a worker called {name}.");
    }
    if crate::agents::BUILTIN_NAMES.contains(&name.as_str()) {
        bail!("{name} is the name of a built-in agent. Pick another name.");
    }
    let t = TEMPLATES.iter().find(|t| t.0 == template.trim().to_lowercase());
    if t.is_none() && !template.trim().is_empty() {
        bail!("There's no {template} template. Templates: {}.", TEMPLATES.iter().map(|t| t.0).collect::<Vec<_>>().join(", "));
    }
    let role = if role.trim().is_empty() { t.map(|t| t.1).unwrap_or("").to_string() } else { role.trim().replace('\n', " ") };
    let prompt = if prompt.trim().is_empty() { t.map(|t| t.4).unwrap_or("").to_string() } else { prompt.trim().to_string() };
    if role.is_empty() || prompt.is_empty() {
        bail!("Pick a template, or say what the worker does and how.");
    }
    let mut front = format!("---\ndescription: {role}\nmode: all\n");
    if let Some(t) = t {
        front += &format!("model: {}\n", t.2);
        if !t.3.is_empty() {
            front += "tools:\n";
            for off in t.3 {
                front += &format!("  {off}: false\n");
            }
        }
    }
    let d = dir(engine, &name);
    std::fs::create_dir_all(&d)?;
    std::fs::write(d.join("worker.md"), format!("{front}routines:\n---\n{prompt}\n"))?;
    std::fs::write(d.join("memory.md"), format!("# What {name} has learned\n"))?;
    Ok(json!({"name": name, "dir": d}))
}

pub fn remove(engine: &Engine, name: &str) -> Result<()> {
    let name = clean(name);
    if !is_worker(engine, &name) {
        bail!("There's no worker called {name}.");
    }
    std::fs::remove_dir_all(dir(engine, &name))?;
    Ok(())
}

/// Add a note to a worker's memory. `by` is "owner" for your corrections.
pub fn remember(engine: &Engine, name: &str, note: &str, by: &str) -> Result<String> {
    let name = clean(name);
    if !is_worker(engine, &name) {
        bail!("There's no worker called {name}.");
    }
    let note = note.trim().replace('\n', " ");
    if note.is_empty() {
        bail!("Say what to remember.");
    }
    if memory(engine, &name).iter().any(|m| m.ends_with(&note)) {
        return Ok("Already remembered.".into());
    }
    let line = if by == "owner" { format!("- {} (from the owner, {})\n", note, today()) } else { format!("- {} ({})\n", note, today()) };
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir(engine, &name).join("memory.md"))?;
    f.write_all(line.as_bytes())?;
    Ok(format!("Remembered: {note}"))
}

pub fn memory_json(engine: &Engine, name: &str) -> Result<Value> {
    let name = clean(name);
    if !is_worker(engine, &name) {
        bail!("There's no worker called {name}.");
    }
    Ok(json!({"name": name, "notes": memory(engine, &name), "file": dir(engine, &name).join("memory.md")}))
}

/// Forget one note (numbered from 1, as listed).
pub fn forget(engine: &Engine, name: &str, n: usize) -> Result<String> {
    let name = clean(name);
    let p = dir(engine, &name).join("memory.md");
    let text = std::fs::read_to_string(&p).map_err(|_| anyhow::anyhow!("There's no worker called {name}."))?;
    let mut i = 0;
    let mut gone = None;
    let kept: Vec<&str> = text
        .lines()
        .filter(|l| {
            if l.trim_start().starts_with("- ") {
                i += 1;
                if i == n {
                    gone = Some(l.trim().trim_start_matches("- ").to_string());
                    return false;
                }
            }
            true
        })
        .collect();
    let Some(gone) = gone else { bail!("{name} has no note {n}.") };
    std::fs::write(&p, kept.join("\n") + "\n")?;
    Ok(format!("Forgot: {gone}"))
}

/// Add a routine: a job the worker does on a schedule, in the project Ocadox has open.
pub fn add_routine(engine: &Engine, name: &str, days: &str, at: &str, task: &str) -> Result<Value> {
    let name = clean(name);
    let Some(text) = read(engine, &name) else { bail!("There's no worker called {name}.") };
    let line = format!("  - {}{at}: {}", if days.trim().is_empty() { String::new() } else { format!("{} ", days.trim().to_lowercase().replace(' ', "")) }, task.trim().replace('\n', " "));
    if parse_routine(&line).is_none() {
        bail!("Give a time as HH:MM (24-hour) and say what to do, like 09:00 and \"Check new issues\".");
    }
    let Some(pos) = text.find("routines:\n") else {
        // Older file without the line: add it before the end of the front matter.
        let Some(end) = text.trim_start().strip_prefix("---").and_then(|r| r.find("\n---")).map(|e| e + 3 + (text.len() - text.trim_start().len())) else {
            bail!("{name}'s worker.md has no front matter.");
        };
        let new = format!("{}\nroutines:\n{line}{}", &text[..end], &text[end..]);
        std::fs::write(dir(engine, &name).join("worker.md"), new)?;
        return Ok(json!({"name": name, "routines": routines_of(&read(engine, &name).unwrap_or_default()).len()}));
    };
    let at_end = pos + "routines:\n".len();
    let new = format!("{}{line}\n{}", &text[..at_end], &text[at_end..]);
    std::fs::write(dir(engine, &name).join("worker.md"), new)?;
    Ok(json!({"name": name, "routines": routines_of(&read(engine, &name).unwrap_or_default()).len()}))
}

/// Every worker's routines, as scheduled tasks for the schedule loop.
pub fn schedules(engine: &Engine) -> Vec<crate::config::ScheduleSpec> {
    names(engine)
        .into_iter()
        .flat_map(|n| {
            let rs = read(engine, &n).map(|t| routines_of(&t)).unwrap_or_default();
            rs.into_iter().enumerate().map(move |(i, r)| crate::config::ScheduleSpec { name: format!("{n} routine {}", i + 1), task: format!("@{n} {}", r.task), at: r.at, days: r.days, enabled: true, mode: "build".into() })
        })
        .collect()
}

/// Give a worker a job in the project Ocadox has open.
pub fn ask(engine: &std::sync::Arc<Engine>, name: &str, task: &str, quiet: bool) -> Result<String> {
    let name = clean(name);
    if !is_worker(engine, &name) {
        bail!("There's no worker called {name}.");
    }
    if task.trim().is_empty() {
        bail!("Say what {name} should do.");
    }
    let opts = crate::engine::RunOpts { agent: Some(name.clone()), source: Some(format!("worker: {name}")), quiet: Some(quiet), ..Default::default() };
    Ok(engine.start_run_opts(task, opts)?.id.clone())
}

/// Note a finished job in the worker's log.
pub fn log_job(engine: &Engine, name: &str, run_id: &str, task: &str, state: &str) {
    let ws = engine.cfg.read().unwrap().workspace.clone();
    let line = json!({"at": chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(), "runId": run_id, "task": task, "state": state, "project": ws}).to_string() + "\n";
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir(engine, name).join("log.jsonl")) {
        let _ = f.write_all(line.as_bytes());
    }
}

pub fn log(engine: &Engine, name: &str, last: usize) -> Vec<Value> {
    let text = std::fs::read_to_string(dir(engine, &clean(name)).join("log.jsonl")).unwrap_or_default();
    let all: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    all[all.len().saturating_sub(last)..].iter().rev().cloned().collect()
}

// ---------------------------------------------------------------- the desk

/// A worker's own folder, kept between jobs and projects: notes, drafts,
/// pages it read, scripts it wrote for itself.
pub fn desk(engine: &Engine, name: &str) -> PathBuf {
    dir(engine, &clean(name)).join("desk")
}

fn desk_path(engine: &Engine, name: &str, rel: &str) -> Result<PathBuf> {
    let rel = rel.trim().trim_start_matches("desk/").trim_start_matches(['/', '\\']);
    if rel.split(['/', '\\']).any(|p| p == "..") || std::path::Path::new(rel).is_absolute() {
        bail!("Desk paths stay inside the desk: use a name like notes/serde.md.");
    }
    Ok(desk(engine, name).join(rel))
}

/// The desk tool: list, read or write a file on the worker's own desk.
pub fn desk_tool(engine: &Engine, name: &str, action: &str, path: &str, content: &str) -> Result<String> {
    let base = desk(engine, name);
    std::fs::create_dir_all(&base)?;
    match action {
        "list" | "" => {
            let mut files = vec![];
            let mut stack = vec![base.clone()];
            while let Some(d) = stack.pop() {
                for e in std::fs::read_dir(&d)?.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else {
                        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                        files.push(format!("{} ({} KB)", p.strip_prefix(&base).unwrap_or(&p).to_string_lossy().replace('\\', "/"), size.div_ceil(1024)));
                    }
                }
            }
            files.sort();
            Ok(if files.is_empty() { "Your desk is empty.".into() } else { files.join("\n") })
        }
        "read" => {
            let p = desk_path(engine, name, path)?;
            let t = std::fs::read_to_string(&p).map_err(|_| anyhow::anyhow!("There's no {path} on your desk."))?;
            Ok(t.chars().take(20_000).collect())
        }
        "write" => {
            let p = desk_path(engine, name, path)?;
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(&p, content)?;
            Ok(format!("Saved desk/{} ({} bytes).", path.trim_start_matches("desk/"), content.len()))
        }
        other => bail!("The desk does list, read or write, not {other}."),
    }
}

/// Save text to a worker's desk (web pages it read).
pub fn desk_save(engine: &Engine, name: &str, path: &str, content: &str) -> Result<String> {
    desk_tool(engine, name, "write", path, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_routines() {
        let r = parse_routine("  - mon,Fri 09:30: Check new issues").unwrap();
        assert_eq!((r.days, r.at.as_str(), r.task.as_str()), (vec!["mon".to_string(), "fri".to_string()], "09:30", "Check new issues"));
        assert!(parse_routine("- 9am: x").is_none());
        assert!(parse_routine("- 25:00: x").is_none());
        let every = parse_routine("- 07:05: Morning report").unwrap();
        assert!(every.days.is_empty());
        let text = "---\ndescription: x\nroutines:\n  - 09:00: a\n  - sat 10:00: b\nmodel: code\n---\nbody";
        assert_eq!(routines_of(text).len(), 2);
    }
}
