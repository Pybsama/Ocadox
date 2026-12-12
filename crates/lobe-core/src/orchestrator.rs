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
use crate::{repair, specialist};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;

const MAX_STEPS: usize = 8;

pub async fn execute(engine: Arc<Engine>, run: Arc<Run>) {
    let r = match admit(&engine, &run).await {
        Ok(()) => run_inner(&engine, &run).await,
        Err(e) => Err(e),
    };
    finish(&engine, &run, r.is_ok());
    let final_state = match &r {
        Ok(()) => "done",
        Err(e) if e.downcast_ref::<Stopped>().is_some() => "stopped",
        Err(_) => "failed",
    };
    // Hooks and cleanup happen before the run reports its final state, so
    // anything waiting on it sees the finished picture.
    crate::hooks::after_run(&engine, &run, final_state).await;
    // A question leaves nothing to merge.
    if run.mode == "ask" {
        run.sandbox.discard().await;
    }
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

/// Wait for a free run slot (parallel_runs). Benchmark replays skip the queue.
async fn admit(engine: &Arc<Engine>, run: &Arc<Run>) -> Result<()> {
    if run.is_replay {
        return Ok(());
    }
    let mut told = false;
    loop {
        {
            let _g = engine.admission.lock().unwrap();
            let limit = engine.cfg.read().unwrap().parallel_runs.max(1);
            let busy = engine.runs.lock().unwrap().iter().filter(|r| r.id != run.id && !r.is_replay && r.admitted.load(Ordering::SeqCst) && r.active()).count();
            if busy < limit {
                run.admitted.store(true, Ordering::SeqCst);
                return Ok(());
            }
        }
        if !told {
            set_state(engine, run, "queued", Some("It starts when the run ahead of it finishes".into()));
            told = true;
        }
        run.check_stopped()?;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
}

async fn run_inner(engine: &Arc<Engine>, run: &Arc<Run>) -> Result<()> {
    run.sandbox.prepare().await?;
    let root = run.sandbox.root();
    let cache = engine.cfg.read().unwrap().state_dir().join("index");
    let focus = run.task.clone();
    let map = tokio::task::spawn_blocking(move || crate::symbols::index(&root, Some(&cache)).map(&focus, 6000)).await?;
    run.board.lock().unwrap().repo_map = map;

    if run.mode == "ask" {
        return answer(engine, run).await;
    }

    set_state(engine, run, "planning", None);
    let steps = plan(engine, run, &run.task).await?;
    add_steps(engine, run, steps, None);
    if run.review {
        review_plan(engine, run).await?;
    }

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

/// Ask mode: one reasoning step that reads the project and answers. No edits,
/// no checks, nothing to merge.
async fn answer(engine: &Arc<Engine>, run: &Arc<Run>) -> Result<()> {
    set_state(engine, run, "running", None);
    let step = Step {
        id: "a1".into(),
        kind: "reason".into(),
        goal: "Answer the question in the task. Read whatever you need, but change no files. Call finish with the complete answer as the summary, written for the person who asked.".into(),
        files: vec![],
        depends_on: vec![],
        status: "waiting".into(),
        model: None,
        adapter: None,
        reason: None,
        summary: None,
        checkpoint: None,
    };
    add_steps(engine, run, vec![step], None);
    run_steps(engine, run).await?;
    let s = run.board.lock().unwrap().step("a1").cloned();
    match s {
        Some(s) if s.status == "done" => {
            *run.answer.lock().unwrap() = s.summary.clone();
            engine.bus.emit(json!({"type": "answer", "runId": run.id, "model": s.model, "text": s.summary.unwrap_or_default()}));
            Ok(())
        }
        Some(s) => bail!("{}", s.summary.unwrap_or_else(|| "The question couldn't be answered.".into())),
        None => bail!("The question couldn't be answered."),
    }
}

/// Wait for you to approve, edit or send back the plan.
async fn review_plan(engine: &Arc<Engine>, run: &Arc<Run>) -> Result<()> {
    loop {
        *run.plan_answer.lock().unwrap() = None;
        set_state(engine, run, "review", Some("The plan is ready for you to check".into()));
        let steps = run.board.lock().unwrap().steps.clone();
        engine.bus.emit(json!({"type": "plan-review", "runId": run.id, "steps": steps}));
        let ans = loop {
            run.check_stopped()?;
            if let Some(a) = run.plan_answer.lock().unwrap().take() {
                break a;
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        };
        if ans["action"] == "replan" {
            let feedback = ans["feedback"].as_str().unwrap_or("").trim().to_string();
            set_state(engine, run, "planning", Some("Replanning with your notes".into()));
            run.board.lock().unwrap().steps.clear();
            let steps = plan(engine, run, &format!("{}\n\nYou planned this before and the person reviewing the plan said:\n{feedback}\nMake a new plan that takes this into account.", run.task)).await?;
            add_steps(engine, run, steps, None);
            continue;
        }
        if let Some(edited) = ans["steps"].as_array() {
            apply_edits(engine, run, edited);
        }
        engine.bus.emit(json!({"type": "note", "runId": run.id, "text": "You approved the plan.", "from": "you"}));
        return Ok(());
    }
}

/// Your edits to the plan: [{id?, goal, kind?, files?}] in the order you want.
/// Steps you removed are dropped; steps without an id are new.
fn apply_edits(engine: &Engine, run: &Run, edited: &[Value]) {
    let mut b = run.board.lock().unwrap();
    let old = b.steps.clone();
    let mut out: Vec<Step> = vec![];
    let mut n = 0;
    for e in edited {
        let goal = e["goal"].as_str().unwrap_or("").trim().to_string();
        if goal.is_empty() {
            continue;
        }
        let kind = e["kind"].as_str().filter(|k| SKILLS.contains(k) && *k != "plan").map(String::from);
        let files: Option<Vec<String>> = e["files"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect());
        let mut s = match e["id"].as_str().and_then(|id| old.iter().find(|s| s.id == id)) {
            Some(s) => s.clone(),
            None => {
                n += 1;
                Step {
                    id: format!("u{n}"),
                    kind: "code".into(),
                    goal: goal.clone(),
                    files: vec![],
                    depends_on: out.last().map(|p| vec![p.id.clone()]).unwrap_or_default(),
                    status: "waiting".into(),
                    model: None,
                    adapter: None,
                    reason: None,
                    summary: None,
                    checkpoint: None,
                }
            }
        };
        s.goal = goal;
        if let Some(k) = kind {
            s.kind = k;
        }
        if let Some(f) = files {
            s.files = f;
        }
        out.push(s);
    }
    if out.is_empty() {
        return;
    }
    let ids: Vec<String> = out.iter().map(|s| s.id.clone()).collect();
    for s in &mut out {
        s.depends_on.retain(|d| ids.contains(d));
    }
    b.steps = out;
    engine.bus.emit(json!({"type": "plan", "runId": run.id, "steps": b.steps}));
}

async fn plan(engine: &Arc<Engine>, run: &Arc<Run>, prompt: &str) -> Result<Vec<Step>> {
    let route = engine.router.route_with("plan", &run.pins)?;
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
        let mut u = format!("{}{prompt}\n\nProject outline:\n{}", crate::context::block(engine, &[]), if b.repo_map.is_empty() { "(empty project)" } else { &b.repo_map });
        if !b.messages.is_empty() {
            u.push_str(&format!("\n\nThe person also said, during the run:\n- {}", b.messages.join("\n- ")));
        }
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
        let budget = engine.cfg.read().unwrap().budget.clone();
        if let Some(why) = crate::guard::over_budget(run, &budget) {
            return Err(crate::guard::OverBudget(why).into());
        }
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
            let r = engine.router.route_with(&s.kind, &run.pins)?;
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

        let result = if crate::tournament::wanted(engine, run, &step) {
            step.status = "working".into();
            run.board.lock().unwrap().set_step(step.clone());
            match crate::tournament::run(engine, run, &step).await {
                Ok(o) => {
                    step.model = Some(o.model);
                    step.adapter = o.adapter;
                    Ok(o.summary)
                }
                Err(e) => Err(e),
            }
        } else {
            match engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await {
                Err(e) => Err(e),
                Ok(()) => {
                    step.status = "working".into();
                    run.board.lock().unwrap().set_step(step.clone());
                    let r = specialist::work(engine, run, &step).await;
                    engine.scheduler.release(&route.model);
                    r
                }
            }
        };
        match result {
            Ok(summary) => {
                step.summary = Some(summary);
                step.status = "done".into();
                crate::hooks::after_step(engine, run, &step.files).await;
                step.checkpoint = run.sandbox.checkpoint(&format!("lobe {} ({}): {}", step.id, step.model.as_deref().unwrap_or(&route.model), step.goal)).await;
                done.push(step.clone());
                run.board.lock().unwrap().set_step(step.clone());
                // Look at what a UI step built, and have it fixed if something's off.
                crate::look::look_and_fix(engine, run, &step).await;
                continue;
            }
            Err(e) if e.downcast_ref::<Stopped>().is_some() || e.downcast_ref::<crate::guard::OverBudget>().is_some() => return Err(e),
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
    let cmds = run.checks.clone().unwrap_or_else(|| engine.cfg.read().unwrap().checker.commands.clone());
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
    if !run.is_replay {
        for s in steps {
            if let Some(m) = &s.model {
                engine.ledger.outcome(&run.id, &s.id, m, &s.kind, if ok { "check_pass" } else { "check_fail" });
            }
        }
    }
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

/// End-of-run bookkeeping: the electricity receipt, learning from which written
/// lines got changed later, and logging the task for future replays.
fn finish(engine: &Engine, run: &Run, ok: bool) {
    // Receipt.
    let e = engine.cfg.read().unwrap().energy.clone();
    let tin = run.tokens_in.load(Ordering::SeqCst);
    let tout = run.tokens_out.load(Ordering::SeqCst);
    let joules = *run.energy_j.lock().unwrap();
    let measured = run.power_seen.load(Ordering::SeqCst);
    let kwh = joules / 3.6e6;
    let receipt = json!({
        "seconds": (crate::now_secs() - run.started).round(),
        "tokens_in": tin,
        "tokens_out": tout,
        "kwh": if measured { json!((kwh * 10000.0).round() / 10000.0) } else { Value::Null },
        "cost": if measured { json!((kwh * e.price_per_kwh * 10000.0).round() / 10000.0) } else { Value::Null },
        "cloud_cost": ((tin as f64 * e.cloud_input_per_mtok + tout as f64 * e.cloud_output_per_mtok) / 1e6 * 10000.0).round() / 10000.0,
        "currency": e.currency,
        "price_per_kwh": e.price_per_kwh,
        "cloud_input_per_mtok": e.cloud_input_per_mtok,
        "cloud_output_per_mtok": e.cloud_output_per_mtok,
    });
    *run.receipt.lock().unwrap() = Some(receipt.clone());
    engine.bus.emit(json!({"type": "receipt", "runId": run.id, "receipt": receipt}));
    if run.is_replay {
        return;
    }

    // Which written lines were changed later? That's what doubt flags should predict.
    let root = run.sandbox.root();
    let mut per_model: std::collections::BTreeMap<String, Vec<(f64, bool)>> = Default::default();
    let doubts = run.doubts.lock().unwrap().clone();
    for d in &doubts {
        let path = d["path"].as_str().unwrap_or("");
        let Ok(p) = crate::tools::resolve(&root, path) else { continue };
        let final_lines: std::collections::HashSet<String> = std::fs::read_to_string(p).unwrap_or_default().lines().map(|l| l.trim().to_string()).collect();
        let model = d["model"].as_str().unwrap_or("").to_string();
        for l in d["lines"].as_array().into_iter().flatten() {
            let (Some(text), Some(prob)) = (l[0].as_str(), l[1].as_f64()) else { continue };
            if text.trim().is_empty() {
                continue;
            }
            per_model.entry(model.clone()).or_default().push((prob, !final_lines.contains(text.trim())));
        }
    }
    for (m, s) in per_model {
        engine.calibration.add(&m, &s);
    }

    // Log finished tasks so `lobe bench mine` and the night shift can replay them.
    if ok && run.mode == "build" {
        if let Some(base) = run.sandbox.base() {
            let b = run.board.lock().unwrap();
            engine.ledger.task(&json!({
                "run": run.id, "task": run.task, "base": base,
                "checks": engine.cfg.read().unwrap().checker.commands,
                "fix_rounds": run.attempt.load(Ordering::SeqCst),
                "steps": b.steps.iter().map(|s| json!({"id": s.id, "kind": s.kind, "model": s.model})).collect::<Vec<_>>(),
                "at": crate::now_secs(),
            }));
        }
    }
}

fn set_state(engine: &Engine, run: &Run, state: &str, detail: Option<String>) {
    *run.state.lock().unwrap() = state.into();
    crate::runstore::save(engine, run);
    engine.bus.emit(json!({"type": "run", "runId": run.id, "state": state, "task": run.task, "detail": detail, "replay": run.is_replay}));
}
