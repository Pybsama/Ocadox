//! Conversations: the phone screen's chats (and anywhere else that wants
//! them). A thread is a list of turns, and each turn is a run:
//!
//! - **ask**: an answer, with the conversation so far as context, so "and
//!   what about the other one?" means something;
//! - **do**: work on the project. A do right after an unfinished do (not
//!   merged or dropped yet) continues it, its changes in place (a follow-up);
//! - **plan**: the steps first, for you to approve.
//!
//! Slash commands (/image ...) go through as you typed them. Threads live in
//! the project's .ocadox/threads, one file each; answers are kept there too, so
//! old chats read the same after Ocadox restarts.

use crate::engine::{Engine, RunOpts};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Turn {
    pub run_id: String,
    /// What you wrote (the run's task also carries the context).
    pub text: String,
    pub mode: String,
    pub at: u64,
    /// Kept when the run ends.
    pub answer: Option<String>,
    pub state: String,
    pub images: usize,
    /// Work: what changed.
    pub files: usize,
    pub added: usize,
    pub removed: usize,
    /// Pictures, sounds and videos it made (paths inside the run's copy).
    pub media: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Thread {
    pub id: String,
    pub title: String,
    pub created: u64,
    pub updated: u64,
    pub turns: Vec<Turn>,
}

/// How many earlier turns an ask sees, and how much of each answer.
const CONTEXT_TURNS: usize = 6;
const CONTEXT_CHARS: usize = 1500;

fn lock() -> &'static Mutex<()> {
    static L: Mutex<()> = Mutex::new(());
    &L
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn dir(engine: &Engine) -> PathBuf {
    let d = engine.cfg.read().unwrap().state_dir().join("threads");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn valid_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 40 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("There's no chat {id}.");
    }
    Ok(())
}

fn load(engine: &Engine, id: &str) -> Result<Thread> {
    valid_id(id)?;
    let t = std::fs::read_to_string(dir(engine).join(format!("{id}.json"))).map_err(|_| anyhow!("There's no chat {id}."))?;
    Ok(serde_json::from_str(&t)?)
}

fn store(engine: &Engine, t: &Thread) -> Result<()> {
    std::fs::write(dir(engine).join(format!("{}.json", t.id)), serde_json::to_string_pretty(t)?)?;
    Ok(())
}

/// Your chats, newest first.
pub fn list(engine: &Engine) -> Value {
    let _g = lock().lock().unwrap();
    let mut all: Vec<Thread> = std::fs::read_dir(dir(engine)).into_iter().flatten().flatten().filter_map(|e| std::fs::read_to_string(e.path()).ok()).filter_map(|t| serde_json::from_str(&t).ok()).collect();
    all.sort_by_key(|b| std::cmp::Reverse(b.updated));
    json!(all
        .iter()
        .map(|t| {
            let last = t.turns.last();
            json!({
                "id": t.id, "title": t.title, "updated": t.updated, "turns": t.turns.len(),
                "last": last.map(|l| l.answer.clone().unwrap_or_else(|| l.text.clone())).unwrap_or_default().chars().take(120).collect::<String>(),
                "working": last.map(|l| matches!(l.state.as_str(), "queued" | "planning" | "running" | "checking" | "fixing" | "awaiting_approval" | "working")).unwrap_or(false),
            })
        })
        .collect::<Vec<_>>())
}

/// A chat with each turn's run as it is now (live while it works).
pub fn get(engine: &Engine, id: &str) -> Result<Value> {
    let t = {
        let _g = lock().lock().unwrap();
        load(engine, id)?
    };
    let runs = engine.runs.lock().unwrap().clone();
    let turns: Vec<Value> = t
        .turns
        .iter()
        .map(|turn| {
            let live = runs.iter().find(|r| r.id == turn.run_id).map(|r| r.summary());
            let mut v = serde_json::to_value(turn).unwrap_or_default();
            if let Some(l) = live {
                v["state"] = l["state"].clone();
                if l["answer"].is_string() {
                    v["answer"] = l["answer"].clone();
                }
                v["receipt"] = l["receipt"].clone();
                v["steps"] = l["steps"].clone();
                v["error"] = l["error"].clone();
                v["live"] = json!(true);
            }
            v
        })
        .collect();
    Ok(json!({"id": t.id, "title": t.title, "created": t.created, "updated": t.updated, "turns": turns}))
}

/// The conversation so far, for an ask to see.
fn context(t: &Thread) -> String {
    let earlier: Vec<String> = t
        .turns
        .iter()
        .rev()
        .take(CONTEXT_TURNS)
        .rev()
        .map(|turn| {
            let mut a = turn.answer.clone().unwrap_or_else(|| match turn.mode.as_str() {
                "do" => format!("(did the work: {})", turn.state),
                _ => "(no answer)".into(),
            });
            if a.chars().count() > CONTEXT_CHARS {
                a = a.chars().take(CONTEXT_CHARS).collect::<String>() + " …";
            }
            format!("You: {}\nLobe: {}", turn.text.trim(), a.trim())
        })
        .collect();
    if earlier.is_empty() {
        String::new()
    } else {
        format!("Our conversation so far:\n\n{}\n\n---\n\n", earlier.join("\n\n"))
    }
}

/// Send a message: in a chat (or a new one with `thread` empty).
pub async fn send(engine: &Arc<Engine>, thread: &str, text: &str, mode: &str, extra: &Value) -> Result<Value> {
    let text = text.trim();
    if text.is_empty() {
        bail!("Write a message first.");
    }
    let mode = match mode {
        "" | "ask" | "chat" => "ask",
        "do" | "build" => "do",
        "plan" => "plan",
        other => bail!("There's no mode {other}: ask, do or plan."),
    };
    let mut t = if thread.is_empty() {
        let n = now();
        let id = format!("c{n:x}{:04x}", rand::random::<u16>());
        Thread { id, title: text.lines().next().unwrap_or("").trim_start_matches('/').chars().take(60).collect(), created: n, updated: n, turns: vec![] }
    } else {
        let _g = lock().lock().unwrap();
        load(engine, thread)?
    };
    if t.turns.last().map(|l| l.answer.is_none() && engine.runs.lock().unwrap().iter().any(|r| r.id == l.run_id && r.active())).unwrap_or(false) {
        bail!("Ocadox is still on the last message. Wait for it, or stop it first.");
    }

    // Listen before the run starts so nothing it makes is missed.
    let mut events = engine.bus.subscribe();
    let mut opts = RunOpts::from_json(extra);
    let slash = text.starts_with('/');
    let run = match mode {
        "ask" => {
            opts.mode = Some("ask".into());
            let task = if slash { text.to_string() } else { format!("{}{text}", context(&t)) };
            engine.start_run_opts(&task, opts)?
        }
        "do" => {
            // Carry on with the last piece of work if it's still open.
            let prev = t.turns.iter().rev().find(|x| x.mode == "do").and_then(|x| engine.runs.lock().unwrap().iter().find(|r| r.id == x.run_id).cloned());
            match prev.filter(|p| !p.active() && matches!(p.state().as_str(), "done" | "review" | "failed" | "stopped")) {
                Some(p) if !slash => engine.follow_up(&p, text).await?,
                _ => {
                    opts.mode = Some("build".into());
                    opts.style.get_or_insert_with(|| "agent".into());
                    engine.start_run_opts(text, opts)?
                }
            }
        }
        _ => {
            opts.mode = Some("build".into());
            opts.style = Some("steps".into());
            opts.review = true;
            engine.start_run_opts(text, opts)?
        }
    };
    let images = extra["images"].as_array().map(|a| a.len()).unwrap_or(0);
    t.turns.push(Turn { run_id: run.id.clone(), text: text.to_string(), mode: mode.into(), at: now(), answer: None, state: run.state(), images, ..Default::default() });
    t.updated = now();
    {
        let _g = lock().lock().unwrap();
        store(engine, &t)?;
    }
    engine.bus.emit(json!({"type": "thread", "id": t.id, "runId": run.id}));

    // Keep the answer in the chat when the run ends.
    let (eng, tid, rid, out) = (engine.clone(), t.id.clone(), run.id.clone(), json!({"thread": t.id, "runId": run.id, "title": t.title}));
    tokio::spawn(async move {
        let mut media: Vec<String> = vec![];
        loop {
            tokio::select! {
                e = events.recv() => match e {
                    Ok(e) => {
                        if e["type"] == "media" && e["state"] == "made" && e["runId"] == rid.as_str() {
                            if let Some(p) = e["path"].as_str() {
                                media.push(p.to_string());
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
                },
                _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
            }
            if !run.active() {
                break;
            }
        }
        // Work has no answer of its own: say what changed.
        let (mut files, mut added, mut removed) = (0, 0, 0);
        if run.mode == "build" {
            let diff = run.sandbox.diff().await;
            files = diff.lines().filter(|l| l.starts_with("diff --git ")).count();
            added = diff.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count();
            removed = diff.lines().filter(|l| l.starts_with('-') && !l.starts_with("---")).count();
        }
        let state = run.state();
        let answer = run.answer.lock().unwrap().clone().or_else(|| run.error.lock().unwrap().clone().map(|e| format!("Stopped: {e}"))).or_else(|| {
            Some(match (state.as_str(), files) {
                (_, 0) => "Done. Nothing needed to change.".to_string(),
                ("done" | "review", n) => format!("Changed {n} file{} (+{added} −{removed}). Merge it when it looks right.", if n == 1 { "" } else { "s" }),
                (s, n) => format!("Ended ({s}) after changing {n} file{}.", if n == 1 { "" } else { "s" }),
            })
        });
        let _g = lock().lock().unwrap();
        if let Ok(mut t) = load(&eng, &tid) {
            if let Some(turn) = t.turns.iter_mut().find(|x| x.run_id == rid) {
                turn.answer = answer;
                turn.state = state;
                turn.files = files;
                turn.added = added;
                turn.removed = removed;
                turn.media = media;
            }
            t.updated = now();
            let _ = store(&eng, &t);
        }
        eng.bus.emit(json!({"type": "thread", "id": tid, "runId": rid, "done": true}));
    });
    Ok(out)
}

pub fn rename(engine: &Engine, id: &str, title: &str) -> Result<()> {
    let title: String = title.trim().chars().take(80).collect();
    if title.is_empty() {
        bail!("Give the chat a name.");
    }
    let _g = lock().lock().unwrap();
    let mut t = load(engine, id)?;
    t.title = title;
    store(engine, &t)
}

pub fn delete(engine: &Engine, id: &str) -> Result<()> {
    valid_id(id)?;
    let _g = lock().lock().unwrap();
    std::fs::remove_file(dir(engine).join(format!("{id}.json"))).map_err(|_| anyhow!("There's no chat {id}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_keeps_the_last_turns_short() {
        let mut t = Thread::default();
        for i in 0..9 {
            t.turns.push(Turn { text: format!("q{i}"), mode: "ask".into(), answer: Some("a".repeat(if i == 8 { 3000 } else { 5 })), ..Default::default() });
        }
        let c = context(&t);
        assert!(c.starts_with("Our conversation so far:"));
        assert!(!c.contains("You: q2") && c.contains("You: q3") && c.contains("You: q8"));
        assert!(c.contains(" …") && c.len() < 3000);
        assert_eq!(context(&Thread::default()), "");
        assert!(valid_id("../x").is_err() && valid_id("c19a2b3c").is_ok());
    }
}
