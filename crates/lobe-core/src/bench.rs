//! Your own leaderboard: `lobe bench mine`.
//!
//! Every finished task is logged with the commit it started from and the
//! checks it had to pass. A benchmark replays those tasks from their original
//! commits with one model pinned to a kind of work, unattended, and scores it:
//!
//!   finished with checks passing on the first try  = 1.0
//!   finished, but needed fix rounds                = 0.6
//!   failed or stopped                              = 0
//!
//! When the task built a UI and the vision model looked at it, the score is
//! half that and half the look score (0–100 for how good the page looks and
//! how closely it follows your design brief), so the routing for UI work
//! favours models that build pages you'd keep, not just pages that pass.
//!
//! The night shift uses the same replay to decide whether a freshly trained
//! adapter is better than what you have.

use crate::engine::Engine;
use crate::run::Run;
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Task {
    pub task: String,
    pub base: String,
    pub checks: Vec<String>,
}

/// Past tasks worth replaying, newest first, one per (task, base).
pub fn tasks(engine: &Engine, limit: usize) -> Vec<Task> {
    let mut seen = HashSet::new();
    let mut out = vec![];
    for t in engine.ledger.read_jsonl("tasks.jsonl").into_iter().rev() {
        let (Some(task), Some(base)) = (t["task"].as_str(), t["base"].as_str()) else { continue };
        if !seen.insert(format!("{task}\u{0}{base}")) {
            continue;
        }
        let checks = t["checks"].as_array().map(|a| a.iter().filter_map(|c| c.as_str().map(String::from)).collect()).unwrap_or_default();
        out.push(Task { task: task.into(), base: base.into(), checks });
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Replay one task with `pins`, wait for it, score it, clean up.
pub async fn replay(engine: &Arc<Engine>, t: &Task, pins: &BTreeMap<String, String>) -> Value {
    let run = match engine.start_run_with(&t.task, Some(t.base.clone()), true, pins.clone(), Some(t.checks.clone())) {
        Ok(r) => r,
        Err(e) => return json!({"task": t.task, "score": 0.0, "state": "failed", "error": e.to_string()}),
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(60 * 30);
    while run.receipt.lock().unwrap().is_none() || run.active() {
        if std::time::Instant::now() > deadline {
            run.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let result = score(&run);
    run.sandbox.discard().await;
    engine.runs.lock().unwrap().retain(|r| r.id != run.id);
    result
}

fn score(run: &Run) -> Value {
    let state = run.state();
    let fixes = run.attempt.load(std::sync::atomic::Ordering::SeqCst);
    let works = match (state.as_str(), fixes) {
        ("done", 0) => 1.0,
        ("done", _) => 0.6,
        _ => 0.0,
    };
    let looks: Vec<f64> = run.look_scores.lock().unwrap().values().copied().collect();
    let look = (!looks.is_empty()).then(|| looks.iter().sum::<f64>() / looks.len() as f64);
    let score = match look {
        Some(l) if works > 0.0 => 0.5 * works + 0.5 * l / 100.0,
        _ => works,
    };
    let r = run.receipt.lock().unwrap().clone().unwrap_or(json!({}));
    json!({
        "task": run.task, "state": state, "fix_rounds": fixes, "score": score, "works": works, "look": look,
        "seconds": r["seconds"], "tokens": r["tokens_in"].as_u64().unwrap_or(0) + r["tokens_out"].as_u64().unwrap_or(0),
        "error": *run.error.lock().unwrap(),
    })
}

/// Benchmark `models` on `skill` over your last `limit` tasks.
/// `progress` is called with (model, task index, result) as results come in.
/// Where the tasks come from: your finished tasks, or the built-in practice
/// set when there are none yet (or you ask for it).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Yours,
    Practice,
    /// Yours when you have any, otherwise practice.
    Auto,
}

/// The practice set: five small tasks, each in a fresh folder with tests the
/// model doesn't see until it's done. Scored like replays.
async fn practice(engine: &Arc<Engine>, pins: &BTreeMap<String, String>, t: &crate::compare::Task) -> Value {
    let r = crate::compare::one_pinned(engine, t, pins.clone(), 30).await;
    let pass = r["pass"] == true;
    let fixes = r["agent_info"]["fix_rounds"].as_u64().unwrap_or(0);
    let score = match (pass, fixes) {
        (true, 0) => 1.0,
        (true, _) => 0.6,
        _ => 0.0,
    };
    json!({
        "task": t.name, "state": if pass { "done" } else { "failed" }, "fix_rounds": fixes, "score": score, "works": score, "look": null,
        "seconds": r["seconds"], "tokens": r["agent_info"]["tokens"],
        "error": if pass { Value::Null } else { r["agent_info"]["error"].clone() }, "check_output": if pass { Value::Null } else { r["check_output"].clone() },
    })
}

pub async fn mine(engine: &Arc<Engine>, skill: &str, models: &[String], limit: usize, progress: impl Fn(&str, usize, &Value)) -> Result<Value> {
    mine_from(engine, skill, models, limit, Source::Yours, progress).await
}

pub async fn mine_from(engine: &Arc<Engine>, skill: &str, models: &[String], limit: usize, source: Source, progress: impl Fn(&str, usize, &Value)) -> Result<Value> {
    let items = if source == Source::Practice { vec![] } else { tasks(engine, limit) };
    let use_practice = source == Source::Practice || (source == Source::Auto && items.is_empty());
    if items.is_empty() && !use_practice {
        bail!("There are no finished tasks to replay yet. Run a few tasks first; each one that finishes becomes a test. Or add --practice to use Lobe's built-in tasks.");
    }
    let practice_tasks: Vec<crate::compare::Task> = if use_practice {
        if crate::proc::which(crate::compare::py()).is_none() {
            bail!("The practice tasks are checked with Python, and `{}` isn't installed. Install Python 3 (python.org, and tick \"Add to PATH\"), or run a few of your own tasks first.", crate::compare::py());
        }
        crate::compare::builtin().into_iter().take(limit.max(1)).collect()
    } else {
        vec![]
    };
    let count = if use_practice { practice_tasks.len() } else { items.len() };
    let mut rows = vec![];
    for m in models {
        let mut pins = BTreeMap::new();
        pins.insert(skill.to_string(), m.clone());
        let mut results = vec![];
        for i in 0..count {
            let r = if use_practice { practice(engine, &pins, &practice_tasks[i]).await } else { replay(engine, &items[i], &pins).await };
            progress(m, i, &r);
            results.push(r);
        }
        let n = results.len() as f64;
        let total: f64 = results.iter().map(|r| r["score"].as_f64().unwrap_or(0.0)).sum();
        rows.push(json!({
            "model": m,
            "score": (total / n * 1000.0).round() / 10.0,
            "passed": results.iter().filter(|r| r["state"] == "done").count(),
            "first_try": results.iter().filter(|r| r["score"].as_f64() == Some(1.0)).count(),
            "avg_seconds": (results.iter().filter_map(|r| r["seconds"].as_f64()).sum::<f64>() / n).round(),
            "tokens": results.iter().filter_map(|r| r["tokens"].as_u64()).sum::<u64>(),
            "look": avg_look(&results),
            "results": results,
        }));
    }
    rows.sort_by(|a, b| b["score"].as_f64().partial_cmp(&a["score"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
    let report = json!({"skill": skill, "tasks": count, "suite": if use_practice { "practice" } else { "yours" }, "at": crate::now_secs(), "models": rows});
    let dir = engine.cfg.read().unwrap().state_dir().join("bench");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("latest.json"), serde_json::to_string_pretty(&report)?);
    let _ = std::fs::write(dir.join(format!("mine-{skill}-{}.json", crate::now_secs() as u64)), serde_json::to_string_pretty(&report)?);
    Ok(report)
}

fn avg_look(results: &[Value]) -> Value {
    let l: Vec<f64> = results.iter().filter_map(|r| r["look"].as_f64()).collect();
    if l.is_empty() {
        Value::Null
    } else {
        json!((l.iter().sum::<f64>() / l.len() as f64).round())
    }
}

/// Write benchmark scores into .lobe/scores.json so routing uses them.
pub fn apply(engine: &Engine, report: &Value) -> Result<()> {
    let skill = report["skill"].as_str().unwrap_or("code").to_string();
    let p = engine.cfg.read().unwrap().state_dir().join("scores.json");
    let mut scores: serde_json::Map<String, Value> = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    for row in report["models"].as_array().into_iter().flatten() {
        let (Some(m), Some(s)) = (row["model"].as_str(), row["score"].as_f64()) else { continue };
        let e = scores.entry(m.to_string()).or_insert_with(|| json!({}));
        if !e["skills"].is_object() {
            e["skills"] = json!({});
        }
        e["skills"][&skill] = json!(s);
    }
    std::fs::write(&p, serde_json::to_string_pretty(&Value::Object(scores))?)?;
    // Apply to the live config too.
    let mut cfg = engine.cfg.write().unwrap();
    for row in report["models"].as_array().into_iter().flatten() {
        if let (Some(m), Some(s)) = (row["model"].as_str(), row["score"].as_f64()) {
            if let Some(model) = cfg.models.iter_mut().find(|x| x.id == m) {
                model.skills.insert(skill.clone(), s);
            }
        }
    }
    Ok(())
}

/// The models worth testing for a skill: usable ones that claim it, best first.
pub fn candidates(engine: &Engine, skill: &str, max: usize) -> Vec<String> {
    let cfg = engine.cfg.read().unwrap().clone();
    let mut v: Vec<(String, f64)> = cfg
        .models
        .iter()
        .filter(|m| engine.router.usable(&m.id) && crate::hw::vram::estimate(m, None).total <= engine.scheduler.budget_for(&m.id))
        .filter_map(|m| m.skills.get(skill).filter(|s| **s > 0.0).map(|s| (m.id.clone(), *s)))
        .collect();
    v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    v.into_iter().take(max).map(|x| x.0).collect()
}
