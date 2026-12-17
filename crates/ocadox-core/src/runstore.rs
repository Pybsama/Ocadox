//! Runs survive restarts.
//!
//! Every state change writes the run to `.ocadox/runs/<id>.json`. On start,
//! Ocadox loads the recent ones back, with their branches and worktrees, so a
//! run you haven't reviewed yet is still there to merge, pick from, follow up
//! or open a pull request from. A run that was working when Ocadox closed comes
//! back as stopped.

use crate::engine::Engine;
use crate::run::Run;
use crate::sandbox::Sandbox;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;

const KEEP: usize = 50;

fn dir(engine: &Engine) -> std::path::PathBuf {
    engine.cfg.read().unwrap().state_dir().join("runs")
}

pub fn save(engine: &Engine, run: &Run) {
    if run.is_replay {
        return;
    }
    let b = run.board.lock().unwrap();
    let v = json!({
        "id": run.id, "task": run.task, "state": run.state(), "error": *run.error.lock().unwrap(),
        "mode": run.mode, "style": run.style, "agent": run.agent, "attempts": run.attempts, "scope": run.scope, "quiet": run.quiet, "source": run.source, "started": run.started,
        "receipt": *run.receipt.lock().unwrap(), "answer": *run.answer.lock().unwrap(),
        "steps": b.steps, "notes": b.notes, "messages": b.messages,
        "look_scores": *run.look_scores.lock().unwrap(),
        "attempt": run.attempt.load(Ordering::SeqCst),
        "sandbox": run.sandbox.snapshot(),
        "saved": crate::now_secs(),
    });
    drop(b);
    let d = dir(engine);
    let _ = std::fs::create_dir_all(&d);
    let _ = std::fs::write(d.join(format!("{}.json", run.id)), serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Load recent runs back into the engine. Returns how many.
pub fn restore(engine: &Arc<Engine>) -> usize {
    let d = dir(engine);
    let Ok(rd) = std::fs::read_dir(&d) else { return 0 };
    let mut saved: Vec<Value> = rd.flatten().filter_map(|e| std::fs::read_to_string(e.path()).ok()).filter_map(|t| serde_json::from_str(&t).ok()).collect();
    saved.sort_by(|a, b| b["started"].as_f64().partial_cmp(&a["started"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
    for old in saved.iter().skip(KEEP) {
        let _ = std::fs::remove_file(d.join(format!("{}.json", old["id"].as_str().unwrap_or("_"))));
    }
    saved.truncate(KEEP);
    saved.reverse();
    let mut n = 0;
    for v in saved {
        let Some(id) = v["id"].as_str() else { continue };
        if engine.runs.lock().unwrap().iter().any(|r| r.id == id) {
            continue;
        }
        let sb = &v["sandbox"];
        let mut sandbox = Sandbox::new(engine.cfg.clone(), engine.governor.clone(), engine.approvals.clone(), engine.bus.clone(), id.to_string());
        let mut worktree = sb["worktree"].as_bool().unwrap_or(false);
        let root = sb["root"].as_str().unwrap_or("").to_string();
        if worktree && !std::path::Path::new(&root).is_dir() {
            worktree = false;
        }
        sandbox.restore(&root, sb["branch"].as_str().map(String::from), sb["base"].as_str().map(String::from), worktree);
        let mut run = Run::new(id.to_string(), v["task"].as_str().unwrap_or("").to_string(), sandbox, engine.bus.clone(), false);
        run.mode = v["mode"].as_str().unwrap_or("build").to_string();
        run.style = v["style"].as_str().unwrap_or("steps").to_string();
        run.agent = v["agent"].as_str().map(String::from);
        run.quiet = v["quiet"].as_bool().unwrap_or(false);
        run.scope = v["scope"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
        run.attempts = v["attempts"].as_u64().unwrap_or(1) as u32;
        run.source = v["source"].as_str().map(String::from);
        run.started = v["started"].as_f64().unwrap_or(0.0);
        let mut state = v["state"].as_str().unwrap_or("stopped").to_string();
        let mut error = v["error"].as_str().map(String::from);
        if matches!(state.as_str(), "planning" | "running" | "checking" | "review" | "queued") {
            state = "stopped".into();
            error = Some("Ocadox was closed while this run was working. Its finished steps are kept.".into());
        }
        if !worktree && !matches!(state.as_str(), "merged" | "discarded") && sb["worktree"].as_bool().unwrap_or(false) {
            state = "discarded".into();
        }
        *run.state.lock().unwrap() = state;
        *run.error.lock().unwrap() = error;
        *run.receipt.lock().unwrap() = Some(v["receipt"].clone()).filter(|r| !r.is_null());
        *run.answer.lock().unwrap() = v["answer"].as_str().map(String::from);
        run.attempt.store(v["attempt"].as_u64().unwrap_or(0) as u32, Ordering::SeqCst);
        if let Ok(ls) = serde_json::from_value(v["look_scores"].clone()) {
            *run.look_scores.lock().unwrap() = ls;
        }
        {
            let mut b = run.board.lock().unwrap();
            b.steps = serde_json::from_value(v["steps"].clone()).unwrap_or_default();
            b.notes = serde_json::from_value(v["notes"].clone()).unwrap_or_default();
            b.messages = serde_json::from_value(v["messages"].clone()).unwrap_or_default();
        }
        let run = Arc::new(run);
        save(engine, &run);
        engine.runs.lock().unwrap().push(run);
        n += 1;
    }
    n
}
