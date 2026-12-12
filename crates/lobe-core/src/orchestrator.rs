//! The brain.
//!
//!   1. The planning lobe splits the task into steps, each tagged with the kind
//!      of skill it needs (code, reason, vision, fast).
//!   2. Ready steps are routed to the best lobe. Steps whose lobe is already in
//!      VRAM go first, so models swap as rarely as possible.
//!   3. Each finished step is a checkpoint.
//!   4. The checker runs your test/lint commands. If they fail, the error goes
//!      back to the brain, which plans a fix. Pass/fail is recorded per model,
//!      which is what "learned" routing uses.

use crate::board::Step;
use crate::config::SKILLS;
use crate::engine::Engine;
use crate::run::{Run, Stopped};
use crate::{repair, repomap, specialist};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;

const MAX_STEPS: usize = 8;

pub async fn execute(engine: Arc<Engine>, run: Arc<Run>) {
    let r = run_inner(&engine, &run).await;
    match r {
        Ok(()) => set_state(&engine, &run, "done", None),
        Err(e) if e.downcast_ref::<Stopped>().is_some() => {
            *run.error.lock().unwrap() = Some(e.to_string());
            set_state(&engine, &run, "stopped", Some(e.to_string()));
        }
        Err(e) => {
            *run.error.lock().unwrap() = Some(e.to_string());
            set_state(&engine, &run, "failed", Some(e.to_string()));
        }
    }
}

async fn run_inner(engine: &Arc<Engine>, run: &Arc<Run>) -> Result<()> {
    run.sandbox.prepare().await?;
    let root = run.sandbox.root();
    let map = tokio::task::spawn_blocking(move || repomap::build(&root, 6000)).await?;
    run.board.lock().unwrap().repo_map = map;

    set_state(engine, run, "planning", None);
    let steps = plan(engine, run, &run.task).await?;
    add_steps(engine, run, steps, None);

    let retries = engine.cfg.read().unwrap().checker.max_retries;
    loop {
        set_state(engine, run, "running", None);
        let done = run_steps(engine, run).await?;
        let Some((ok, output)) = check(engine, run).await else { break };
        record_outcome(engine, run, &done, ok, &output);
        if ok {
            run.board.lock().unwrap().last_failure = None;
            break;
        }
        if run.attempt.load(Ordering::SeqCst) >= retries {
            bail!("The checks still fail after {retries} fix attempts.");
        }
        run.attempt.fetch_add(1, Ordering::SeqCst);
        run.board.lock().unwrap().last_failure = Some(output.clone());
        set_state(engine, run, "planning", Some("Checks failed; planning a fix".into()));
        let fix = plan(engine, run, &format!("The checker failed. Plan the smallest fix.\n\nOriginal task: {}\n\nFailure:\n{output}", run.task)).await?;
        add_steps(engine, run, fix, Some("fix"));
    }
    run.sandbox.checkpoint("lobe: final changes").await;
    Ok(())
}

async fn plan(engine: &Arc<Engine>, run: &Arc<Run>, prompt: &str) -> Result<Vec<Step>> {
    let route = engine.router.route("plan")?;
    let model = engine.model(&route.model)?;
    *run.planner.lock().unwrap() = Some(route.model.clone());
    engine.bus.emit(json!({"type": "route", "runId": run.id, "stepId": "plan", "kind": "plan", "model": route.model, "reason": route.reason, "candidates": route.candidates}));

    let schema = json!({
        "type": "object",
        "properties": {"steps": {"type": "array", "items": {
            "type": "object",
            "properties": {
                "id": {"type": "string"},
                "kind": {"type": "string", "enum": ["code", "reason", "vision", "fast"]},
                "goal": {"type": "string"},
                "files": {"type": "array", "items": {"type": "string"}},
                "depends_on": {"type": "array", "items": {"type": "string"}},
            },
            "required": ["id", "kind", "goal", "files", "depends_on"],
        }}},
        "required": ["steps"],
    });
    let system = format!(
        "[[lobe:plan]] You are the planner for a team of local models.\nSplit the task into at most {MAX_STEPS} small steps. Each step has one kind:\n- reason: investigate, debug, decide (no big edits)\n- code: write or edit code\n- vision: read an image or screenshot named in files\n- fast: docs, changelogs, small text\nName the files each step touches. Use depends_on for order. Prefer fewer, clearer steps.\nReply with JSON only: {{\"steps\": [{{\"id\": \"s1\", \"kind\": \"code\", \"goal\": \"...\", \"files\": [\"...\"], \"depends_on\": []}}]}}"
    );
    let mut user = {
        let b = run.board.lock().unwrap();
        let mut u = format!("{prompt}\n\nProject outline:\n{}", if b.repo_map.is_empty() { "(empty project)" } else { &b.repo_map });
        if !b.steps.is_empty() {
            u.push_str(&format!("\n\nWhat has been done so far:\n{}", b.brief("")));
        }
        u
    };
    user.truncate(user.len());

    let mut text = String::new();
    for attempt in 0..3 {
        let mut msgs = vec![json!({"role": "system", "content": system}), json!({"role": "user", "content": user})];
        if attempt > 0 {
            msgs.push(json!({"role": "assistant", "content": text}));
            msgs.push(json!({"role": "user", "content": "That wasn't a valid plan. Reply with only the JSON object described above."}));
        }
        engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await?;
        let r = engine.chat_streaming(&model, &msgs, Some(schema.clone()), &run.id, "plan").await;
        engine.scheduler.release(&route.model);
        text = r?.text;
        match repair::json(&text).map_err(|e| e.to_string()).and_then(|p| valid_plan(&p.value)) {
            Ok(steps) => return Ok(steps),
            Err(e) => engine.bus.emit(json!({"type": "repair", "runId": run.id, "stepId": "plan", "model": route.model, "error": e})),
        }
    }
    Err(anyhow!("The planner ({}) couldn't produce a valid plan.", route.model))
}

fn valid_plan(j: &Value) -> std::result::Result<Vec<Step>, String> {
    let arr = j.get("steps").and_then(Value::as_array).or_else(|| j.as_array()).filter(|a| !a.is_empty()).ok_or("The plan has no steps.")?;
    let mut out = vec![];
    for (i, s) in arr.iter().take(MAX_STEPS).enumerate() {
        let goal = s["goal"].as_str().filter(|g| !g.is_empty()).ok_or("Every step needs a goal.")?;
        let kind = s["kind"].as_str().filter(|k| SKILLS.contains(k) && *k != "plan").unwrap_or("code");
        let strs = |v: &Value| v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        out.push(Step {
            id: s["id"].as_str().map(String::from).unwrap_or_else(|| format!("s{}", i + 1)),
            kind: kind.into(),
            goal: goal.into(),
            files: strs(&s["files"]),
            depends_on: strs(&s["depends_on"]),
            status: "waiting".into(),
            model: None,
            adapter: None,
            reason: None,
            summary: None,
            checkpoint: None,
        });
    }
    Ok(out)
}

fn add_steps(engine: &Engine, run: &Run, steps: Vec<Step>, prefix: Option<&str>) {
    let attempt = run.attempt.load(Ordering::SeqCst);
    let ids: Vec<String> = steps.iter().map(|s| s.id.clone()).collect();
    let mut b = run.board.lock().unwrap();
    for mut s in steps {
        if prefix.is_some() || b.step(&s.id).is_some() {
            let p = prefix.unwrap_or("x");
            s.id = format!("{p}{attempt}-{}", s.id);
            s.depends_on = s.depends_on.iter().map(|d| if ids.contains(d) { format!("{p}{attempt}-{d}") } else { d.clone() }).collect();
        }
        let own = s.id.clone();
        s.depends_on.retain(|d| *d != own);
        s.status = "waiting".into();
        b.steps.push(s);
    }
    let known: Vec<String> = b.steps.iter().map(|s| s.id.clone()).collect();
    for s in &mut b.steps {
        s.depends_on.retain(|d| known.contains(d));
    }
    engine.bus.emit(json!({"type": "plan", "runId": run.id, "steps": b.steps}));
}

/// Returns steps completed in this pass.
async fn run_steps(engine: &Arc<Engine>, run: &Arc<Run>) -> Result<Vec<Step>> {
    let mut done = vec![];
    loop {
        run.check_stopped()?;
        let (mut ready, waiting) = {
            let mut b = run.board.lock().unwrap();
            let snapshot = b.steps.clone();
            let status_of = |id: &str| snapshot.iter().find(|s| s.id == id).map(|s| s.status.clone()).unwrap_or_else(|| "done".into());
            let mut ready = vec![];
            let mut waiting = 0;
            let mut cascade = vec![];
            for s in &snapshot {
                if s.status != "waiting" {
                    continue;
                }
                let deps: Vec<String> = s.depends_on.iter().map(|d| status_of(d)).collect();
                if deps.iter().any(|d| d == "failed") {
                    let mut f = s.clone();
                    f.status = "failed".into();
                    f.summary = Some("Skipped: a step it depends on failed.".into());
                    cascade.push(f);
                    continue;
                }
                waiting += 1;
                if deps.iter().all(|d| d == "done") {
                    ready.push(s.clone());
                }
            }
            let had_cascade = !cascade.is_empty();
            for f in cascade {
                b.set_step(f);
            }
            if had_cascade {
                continue;
            }
            (ready, waiting)
        };
        if ready.is_empty() {
            if waiting > 0 {
                bail!("The plan has steps that wait on each other in a loop.");
            }
            return Ok(done);
        }

        // Route all ready steps, then take one whose lobe is already loaded.
        let mut routed = vec![];
        for s in ready.drain(..) {
            let r = engine.router.route(&s.kind)?;
            routed.push((s, r));
        }
        routed.sort_by(|a, b| engine.scheduler.swap_cost(&a.1.model).partial_cmp(&engine.scheduler.swap_cost(&b.1.model)).unwrap_or(std::cmp::Ordering::Equal));
        let (mut step, route) = routed.remove(0);
        engine.bus.emit(json!({"type": "route", "runId": run.id, "stepId": step.id, "kind": step.kind, "model": route.model, "reason": route.reason, "candidates": route.candidates}));
        step.model = Some(route.model.clone());
        step.adapter = route.adapter.clone();
        step.reason = Some(route.reason.clone());
        step.status = "loading".into();
        run.board.lock().unwrap().set_step(step.clone());

        let acquired = engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await;
        let result = match acquired {
            Err(e) => Err(e),
            Ok(()) => {
                step.status = "working".into();
                run.board.lock().unwrap().set_step(step.clone());
                let r = specialist::work(engine, run, &step).await;
                engine.scheduler.release(&route.model);
                r
            }
        };
        match result {
            Ok(summary) => {
                step.summary = Some(summary);
                step.status = "done".into();
                step.checkpoint = run.sandbox.checkpoint(&format!("lobe {} ({}): {}", step.id, route.model, step.goal)).await;
                done.push(step.clone());
                run.board.lock().unwrap().set_step(step.clone());
                // Look at what a UI step built, and have it fixed if something's off.
                crate::look::look_and_fix(engine, run, &step).await;
                continue;
            }
            Err(e) if e.downcast_ref::<Stopped>().is_some() => return Err(e),
            Err(e) => {
                step.status = "failed".into();
                step.summary = Some(e.to_string());
                if !engine.cfg.read().unwrap().checker.commands.is_empty() {
                    engine.history.record(&route.model, &step.kind, false);
                }
            }
        }
        run.board.lock().unwrap().set_step(step);
    }
}

/// Runs the checker commands. None if none are configured.
async fn check(engine: &Arc<Engine>, run: &Arc<Run>) -> Option<(bool, String)> {
    let cmds = engine.cfg.read().unwrap().checker.commands.clone();
    if cmds.is_empty() {
        return None;
    }
    set_state(engine, run, "checking", None);
    for cmd in cmds {
        let (r, _) = run.sandbox.command(&cmd, 600, true).await;
        let text = format!("{}\n{}", r.out, r.err).trim().to_string();
        let tail: String = text.chars().rev().take(3000).collect::<Vec<_>>().into_iter().rev().collect();
        let ok = r.code == 0;
        engine.bus.emit(json!({"type": "check", "runId": run.id, "command": cmd, "ok": ok, "output": tail}));
        if !ok {
            return Some((false, format!("$ {cmd} (exit {})\n{tail}\n", r.code)));
        }
    }
    Some((true, String::new()))
}

/// Credit or blame for learned routing. A pass credits every step in the
/// attempt. A failure blames the steps whose files the error mentions; if it
/// mentions none, the plan missed something, so the planner takes the blame.
fn record_outcome(engine: &Engine, run: &Run, steps: &[Step], ok: bool, output: &str) {
    let h = &engine.history;
    let planner = run.planner.lock().unwrap().clone();
    if ok {
        for s in steps {
            if let Some(m) = &s.model {
                h.record(m, &s.kind, true);
            }
        }
        if let Some(p) = planner {
            h.record(&p, "plan", true);
        }
        return;
    }
    let root = run.sandbox.root();
    let mut blamed = false;
    for s in steps {
        let hit = s.files.iter().any(|f| {
            let base = f.rsplit('/').next().unwrap_or(f);
            !base.is_empty() && output.contains(base) && std::path::Path::new(&root).join(f).is_file()
        });
        if hit {
            if let Some(m) = &s.model {
                h.record(m, &s.kind, false);
                blamed = true;
            }
        }
    }
    if !blamed {
        if let Some(p) = planner {
            h.record(&p, "plan", false);
        }
    }
}

fn set_state(engine: &Engine, run: &Run, state: &str, detail: Option<String>) {
    *run.state.lock().unwrap() = state.into();
    engine.bus.emit(json!({"type": "run", "runId": run.id, "state": state, "task": run.task, "detail": detail}));
}
