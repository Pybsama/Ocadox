//! Tournament mode.
//!
//! Local tokens cost only electricity, so for steps that matter Ocadox can have
//! several models attempt the same step, each in its own worktree branched
//! from the run's current state. Your checks pick the winner; if there are no
//! checks, the best reasoning model judges the diffs. The winner's commit is
//! fast-forwarded into the run and the rest are thrown away. Wins and losses
//! are recorded, which is exactly the kind of paired example the night shift
//! learns from.
//!
//! Best-of-N is the same thing for a whole task: in agent mode with
//! `attempts` above 1, the agent's step is attempted that many times, by your
//! coding models in turn (a model used again gets more variety), each in its
//! own copy. It stops at the first attempt that passes your checks, unless
//! you ask it to try them all. With one model it still works: the attempts
//! just differ by sampling.

use crate::board::Step;
use crate::engine::Engine;
use crate::run::Run;
use crate::{repair, specialist};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct Outcome {
    pub model: String,
    pub adapter: Option<String>,
    pub summary: String,
}

/// Should this step be a tournament? Needs the run's own worktree and at
/// least two models that can do the work; otherwise the step runs normally.
pub fn wanted(engine: &Engine, run: &Run, step: &Step) -> bool {
    if best_of(run, step) {
        return run.sandbox.is_worktree();
    }
    let t = engine.cfg.read().unwrap().tournament.clone();
    t.enabled
        && t.size >= 2
        && t.kinds.contains(&step.kind)
        && (!t.only_fixes || step.id.starts_with("fix"))
        && run.sandbox.is_worktree()
        && !run.pins.contains_key(&step.kind)
        && engine.router.ranked(&step.kind).len() >= 2
}

/// Is this step a best-of-N attempt at a whole task?
pub fn best_of(run: &Run, step: &Step) -> bool {
    run.style == "agent" && run.attempts > 1 && step.kind == "code"
}

pub async fn run(engine: &Arc<Engine>, run: &Arc<Run>, step: &Step) -> Result<Outcome> {
    let whole = best_of(run, step);
    let size = if whole { run.attempts as usize } else { engine.cfg.read().unwrap().tournament.size };
    // (model, adapter, temperature)
    let mut entrants: Vec<(String, Option<String>, Option<f64>)> = vec![];
    if let (Some(m), a) = (step.model.clone(), step.adapter.clone()) {
        entrants.push((m, a, None));
    }
    // A pinned model (a custom agent's, or yours) keeps the task: only it repeats.
    let pinned = run.pins.contains_key(&step.kind);
    let mut pool: Vec<(String, Option<String>)> = entrants.iter().map(|e| (e.0.clone(), e.1.clone())).collect();
    if !pinned {
        for c in engine.router.ranked(&step.kind) {
            if !pool.iter().any(|e| e.0 == c.0) {
                pool.push(c);
            }
        }
    }
    for c in pool.iter() {
        if entrants.len() >= size {
            break;
        }
        if !entrants.iter().any(|e| e.0 == c.0) {
            entrants.push((c.0.clone(), c.1.clone(), None));
        }
    }
    if whole {
        // More attempts than models: go round again, with more variety each time.
        let mut round = 1;
        while entrants.len() < size && !pool.is_empty() {
            for c in &pool {
                if entrants.len() >= size {
                    break;
                }
                entrants.push((c.0.clone(), c.1.clone(), Some((0.2 + 0.25 * round as f64).min(0.95))));
            }
            round += 1;
        }
    }
    if entrants.len() < 2 {
        bail!("Only one model can do {} steps right now, so there's no one to compete with.", step.kind);
    }
    let stop_on_pass = whole && engine.cfg.read().unwrap().attempts_stop_on_pass;
    engine.bus.emit(json!({"type": "tournament", "runId": run.id, "stepId": step.id, "state": "start", "best_of": whole, "models": entrants.iter().map(|e| e.0.clone()).collect::<Vec<_>>()}));

    let checks = run.checks.clone().unwrap_or_else(|| engine.cfg.read().unwrap().checker.commands.clone());
    let mut entries: Vec<(Arc<Run>, Step, Value)> = vec![];
    for (i, (model, adapter, temperature)) in entrants.iter().enumerate() {
        run.check_stopped()?;
        let sandbox = run.sandbox.child(&format!("{}-t{}", step.id, i + 1)).await?;
        let mut child = Run::new(run.id.clone(), run.task.clone(), sandbox, engine.bus.clone(), run.is_replay);
        child.pins = run.pins.clone();
        // Same kind of run: its style, agent and folder scope carry over.
        child.style = run.style.clone();
        child.agent = run.agent.clone();
        child.scope = run.scope.clone();
        {
            let src = run.board.lock().unwrap();
            let mut dst = child.board.lock().unwrap();
            dst.steps = src.steps.clone();
            dst.notes = src.notes.clone();
            dst.repo_map = src.repo_map.clone();
            dst.last_failure = src.last_failure.clone();
        }
        let child = Arc::new(child);
        let mut s = step.clone();
        s.id = format!("{}-t{}", step.id, i + 1);
        s.model = Some(model.clone());
        s.adapter = adapter.clone();
        s.temperature = *temperature;
        let label = if whole { format!("Attempt {} of {}", i + 1, entrants.len()) } else { format!("Tournament entrant {} of {}", i + 1, entrants.len()) };
        engine.bus.emit(json!({"type": "route", "runId": run.id, "stepId": s.id, "kind": s.kind, "model": model, "reason": label, "candidates": []}));

        let worked = match engine.scheduler.acquire(model, adapter.as_deref()).await {
            Ok(()) => {
                let r = specialist::work(engine, &child, &s).await;
                engine.scheduler.release(model);
                r
            }
            Err(e) => Err(e),
        };
        let (finished, summary) = match worked {
            Ok(sum) => (true, sum),
            Err(e) if e.downcast_ref::<crate::run::Stopped>().is_some() || e.downcast_ref::<crate::guard::OverBudget>().is_some() => return Err(e),
            Err(e) => (false, e.to_string()),
        };
        child.sandbox.checkpoint(&format!("ocadox {} ({model}): {}", s.id, s.goal)).await;
        let mut passed = Value::Null;
        if finished && !checks.is_empty() {
            let mut ok = true;
            for c in &checks {
                let (r, _) = child.sandbox.command(c, 600, true).await;
                if r.code != 0 {
                    ok = false;
                    break;
                }
            }
            passed = json!(ok);
        }
        let (added, removed) = child.sandbox.churn().await;
        let entry = json!({"n": i + 1, "model": model, "finished": finished, "passed": passed, "added": added, "removed": removed, "summary": summary});
        engine.bus.emit(json!({"type": "tournament", "runId": run.id, "stepId": step.id, "state": "entry", "entry": entry}));
        let passed_now = entry["passed"] == true;
        entries.push((child, s, entry));
        if stop_on_pass && passed_now && i + 1 < entrants.len() {
            engine.bus.emit(json!({"type": "note", "runId": run.id, "text": format!("Attempt {} passed the checks, so the other {} weren't needed.", i + 1, entrants.len() - i - 1)}));
            break;
        }
    }

    // UI steps: look at every page and pick the best-looking one.
    let visual = match visual(engine, run, step, &entries, &checks).await {
        Ok(v) => v,
        Err(e) => {
            cleanup(&entries).await;
            return Err(e);
        }
    };
    // Otherwise: passing checks first, then smaller change. Without checks, a judge decides.
    let (win, why) = if let Some(v) = visual {
        v
    } else if !checks.is_empty() {
        let best = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.2["finished"] == true)
            .max_by_key(|(_, e)| (e.2["passed"] == true, std::cmp::Reverse(e.2["added"].as_u64().unwrap_or(0) + e.2["removed"].as_u64().unwrap_or(0))))
            .map(|(i, _)| i);
        match best {
            Some(i) if entries[i].2["passed"] == true => (i, "Passed the checks with the smallest change".to_string()),
            Some(i) => (i, "Nobody passed the checks; picked the smallest finished change".to_string()),
            None => {
                cleanup(&entries).await;
                bail!("No entrant finished the step.");
            }
        }
    } else {
        judge(engine, run, step, &entries).await?
    };

    let (child, s, entry) = &entries[win];
    run.sandbox.take(&child.sandbox).await?;
    run.doubts.lock().unwrap().extend(child.doubts.lock().unwrap().iter().cloned());
    let had = run.board.lock().unwrap().notes.len();
    let new_notes: Vec<String> = child.board.lock().unwrap().notes.iter().skip(had).cloned().collect();
    run.board.lock().unwrap().notes.extend(new_notes);
    if !run.is_replay {
        for (i, (_, e, _)) in entries.iter().enumerate() {
            let m = e.model.clone().unwrap_or_default();
            engine.ledger.outcome(&run.id, &e.id, &m, &e.kind, if i == win { "tournament_win" } else { "tournament_loss" });
            // With checks, the run's own check credits the winner at the end;
            // here only the attempts that lost are recorded, so none counts twice.
            if i != win || checks.is_empty() {
                engine.history.record(&m, &e.kind, i == win);
            }
        }
    }
    engine.bus.emit(json!({"type": "tournament", "runId": run.id, "stepId": step.id, "state": "winner", "model": s.model, "why": why}));
    let won = if whole { format!("best of {} attempts: {why}", entries.len()) } else { format!("won the tournament: {why}") };
    let out = Outcome { model: s.model.clone().unwrap_or_default(), adapter: s.adapter.clone(), summary: format!("{} ({won})", entry["summary"].as_str().unwrap_or("")) };
    cleanup(&entries).await;
    Ok(out)
}

/// Visual tournament. None when it doesn't apply (not a UI step, no vision
/// model or browser, or no screenshots), so the usual rules decide.
async fn visual(engine: &Arc<Engine>, run: &Arc<Run>, step: &Step, entries: &[(Arc<Run>, Step, Value)], checks: &[String]) -> Result<Option<(usize, String)>> {
    let spec = engine.cfg.read().unwrap().tournament.clone();
    if !spec.visual || !crate::look::is_ui_step(step) {
        return Ok(None);
    }
    let Some(browser) = crate::look::can_look(engine) else { return Ok(None) };
    // Pages that work come first: finished, and passing the checks if anyone did.
    let finished: Vec<usize> = entries.iter().enumerate().filter(|(_, e)| e.2["finished"] == true).map(|(i, _)| i).collect();
    let passed: Vec<usize> = finished.iter().copied().filter(|i| entries[*i].2["passed"] == true).collect();
    let pool = if !checks.is_empty() && !passed.is_empty() { passed } else { finished };
    match pool.len() {
        0 => return Ok(None),
        1 => return Ok(Some((pool[0], if checks.is_empty() { "The only entrant that finished".into() } else { "The only entrant that passed the checks".into() }))),
        _ => {}
    }
    let look = engine.cfg.read().unwrap().look.clone();
    let dir = engine.cfg.read().unwrap().state_dir().join("looks").join(&run.id);
    let _ = std::fs::create_dir_all(&dir);
    let mut shown: Vec<(usize, Vec<u8>)> = vec![];
    for i in &pool {
        let (child, s, _) = &entries[*i];
        match crate::look::capture(&look, &browser, &child.sandbox.root(), s, &dir, &s.id).await {
            Ok(mut c) => shown.push((*i, c.shots.remove(0).1)),
            Err(e) => engine.bus.emit(json!({"type": "note", "runId": run.id, "text": format!("Couldn't screenshot {}: {e}", s.id)})),
        }
    }
    if shown.len() < 2 {
        return Ok(shown.first().map(|(i, _)| (*i, "The only page that rendered".to_string())));
    }
    let images: Vec<Vec<u8>> = shown.iter().map(|x| x.1.clone()).collect();
    let (scores, best, why, reviewer) = crate::look::compare(engine, run, step, &images).await?;
    let pages: Vec<Value> = shown
        .iter()
        .zip(&scores)
        .map(|((i, png), sc)| {
            let e = &entries[*i];
            json!({"n": e.2["n"], "model": e.1.model, "score": sc, "image": crate::design::data_url("page.png", png)})
        })
        .collect();
    let auto = shown[best].0;
    let ask = spec.pick == "you" && !run.is_replay && !run.sandbox.unattended;
    engine.bus.emit(json!({"type": "tournament", "runId": run.id, "stepId": step.id, "state": "pages", "pages": pages, "suggested": entries[auto].2["n"], "reviewer": reviewer, "why": why, "choose": ask}));
    let reason = format!("{reviewer} scored it {:.0} of 100: {why}", scores[best]);
    if !ask {
        run.look_scores.lock().unwrap().insert(step.id.clone(), scores[best]);
        return Ok(Some((auto, reason)));
    }
    // Wait for you to pick a page in the app.
    *run.pick.lock().unwrap() = None;
    let mut waiting = step.clone();
    waiting.status = "choosing".into();
    run.board.lock().unwrap().set_step(waiting);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(spec.pick_wait_secs.max(5));
    let chosen = loop {
        run.check_stopped()?;
        let p = run.pick.lock().unwrap().take();
        if let Some((sid, n)) = p {
            if sid == step.id {
                if let Some(k) = shown.iter().position(|(i, _)| entries[*i].2["n"].as_u64() == Some(n as u64)) {
                    break Some(k);
                }
            }
        }
        if std::time::Instant::now() > deadline {
            break None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    };
    let (k, reason) = match chosen {
        Some(k) => (k, "You picked it".to_string()),
        None => (best, format!("You didn't pick in time, so the vision model's choice stands. {reason}")),
    };
    run.look_scores.lock().unwrap().insert(step.id.clone(), scores[k]);
    Ok(Some((shown[k].0, reason)))
}

async fn cleanup(entries: &[(Arc<Run>, Step, Value)]) {
    for (c, _, _) in entries {
        c.sandbox.discard().await;
    }
}

/// No checks to decide: show the reasoning ocadox every finished diff.
async fn judge(engine: &Arc<Engine>, run: &Arc<Run>, step: &Step, entries: &[(Arc<Run>, Step, Value)]) -> Result<(usize, String)> {
    let finished: Vec<usize> = entries.iter().enumerate().filter(|(_, e)| e.2["finished"] == true).map(|(i, _)| i).collect();
    match finished.len() {
        0 => {
            cleanup(entries).await;
            bail!("No entrant finished the step.")
        }
        1 => return Ok((finished[0], "The only entrant that finished".into())),
        _ => {}
    }
    let route = engine.router.route_with("reason", &run.pins)?;
    let model = engine.model(&route.model)?;
    let mut text = format!("Step goal: {}\n\nSeveral attempts were made. Pick the one that best achieves the goal with correct, clean code.\n", step.goal);
    for (n, i) in finished.iter().enumerate() {
        let d = entries[*i].0.sandbox.diff().await;
        let d: String = d.chars().take(3500).collect();
        text.push_str(&format!("\n=== Attempt {} ===\n{d}\n", n + 1));
    }
    text.push_str("\nReply with JSON only: {\"winner\": <attempt number>, \"why\": \"one sentence\"}");
    let msgs = vec![json!({"role": "system", "content": "[[ocadox:judge]] You compare code changes and pick the best one. Be decisive."}), json!({"role": "user", "content": text})];
    engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await?;
    let r = engine.chat_streaming(&model, &msgs, None, &run.id, &format!("{}-judge", step.id)).await;
    engine.scheduler.release(&route.model);
    let j = repair::json(&r?.text).map(|p| p.value).unwrap_or(json!({}));
    let pick = j["winner"].as_u64().map(|w| w as usize).filter(|w| *w >= 1 && *w <= finished.len()).unwrap_or(1);
    Ok((finished[pick - 1], format!("{} judged it best: {}", route.model, j["why"].as_str().unwrap_or("no reason given"))))
}
