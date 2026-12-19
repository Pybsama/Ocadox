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
    // Last guard for a folder-scoped task: whatever else changed files outside
    // the folder (the checks, an MCP tool) is undone before you see the result.
    let start = run.scope_start.lock().unwrap().take();
    if let Some(start) = start {
        let undone = crate::folders::undo_outside(&run.sandbox.root(), &run.scope, &start).await;
        if !undone.is_empty() {
            engine.bus.emit(json!({"type": "log", "runId": run.id, "text": format!("Undid changes outside {}: {}", crate::folders::describe(&run.scope), undone.join(", "))}));
        }
    }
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
    // After the final state, so it reports how the run really ended.
    if run.quiet {
        quiet_summary(&engine, &run).await;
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
    for (name, bytes) in &run.attachments {
        let p = std::path::Path::new(&run.sandbox.root()).join(name);
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, bytes);
    }
    if !run.scope.is_empty() {
        *run.scope_start.lock().unwrap() = Some(crate::folders::snapshot(&run.sandbox.root()).await);
    }
    let root = run.sandbox.root();
    let cache = engine.cfg.read().unwrap().state_dir().join("index");
    let focus = run.task.clone();
    let map = tokio::task::spawn_blocking(move || crate::symbols::index(&root, Some(&cache)).map(&focus, 6000)).await?;
    run.board.lock().unwrap().repo_map = map;
    let root = run.sandbox.root();
    *run.lang.lock().unwrap() = tokio::task::spawn_blocking(move || crate::failure::main_language(&root)).await.unwrap_or(None);

    if run.mode == "ask" {
        return answer(engine, run).await;
    }

    let agent = run.style == "agent";
    if agent {
        // Agent mode: no plan. One agent takes the whole task, works in a
        // loop, runs the checks itself and calls other models as helpers.
        let mut first = agent_step("s1", &run.task);
        if let Some(k) = &run.kind_hint {
            first.kind = k.clone();
        } else if is_writing(&run.task) {
            first.kind = "write".into();
        }
        if first.kind == "code" && engine.cfg.read().unwrap().agent_brief {
            if let Some((model, text)) = brief(engine, run).await {
                first.goal = format!("{}\n\nA brief from {model}, who looked at the project first (a starting point, not orders):\n{text}", run.task);
            }
        }
        add_steps(engine, run, vec![first], None);
    } else {
        set_state(engine, run, "planning", None);
        let steps = plan(engine, run, &run.task).await?;
        add_steps(engine, run, steps, None);
        if run.review {
            review_plan(engine, run).await?;
        }
    }

    let retries = engine.cfg.read().unwrap().checker.max_retries;
    let esc = engine.cfg.read().unwrap().escalate.clone();
    // The failure being fixed, and the commit from before the first fix, so a
    // fix that works can be remembered with the change that did it.
    let mut fixing: Option<(String, Option<String>)> = None;
    let mut reviews = 0;
    loop {
        set_state(engine, run, "running", None);
        let before = run.sandbox.head().await;
        let done = run_steps(engine, run).await?;
        let Some((ok, mut output)) = check(engine, run).await else { break };
        record_outcome(engine, run, &done, ok, &output);
        if ok {
            run.board.lock().unwrap().last_failure = None;
            if let Some((failure, Some(start))) = fixing.take() {
                if esc.past_fixes && !run.is_replay {
                    let diff = run.sandbox.diff_since(&start).await;
                    let dir = engine.cfg.read().unwrap().state_dir();
                    crate::failure::remember(&dir, &failure, &diff);
                }
            }
            run.tried.lock().unwrap().clear();
            // A second opinion before it counts as done.
            let rounds = engine.cfg.read().unwrap().review.rounds;
            if engine.cfg.read().unwrap().review.enabled && run.mode == "build" && reviews < rounds {
                reviews += 1;
                if let Some(problems) = review(engine, run, &done).await {
                    run.board.lock().unwrap().last_failure = Some(problems.clone());
                    let goal = format!("A reviewer looked at the change and found problems. Fix them, and keep the checks passing.\n\nOriginal task: {}\n\nWhat the reviewer found:\n{problems}", run.task);
                    if agent {
                        add_steps(engine, run, vec![agent_step("s1", &goal)], Some("review"));
                    } else {
                        set_state(engine, run, "planning", Some("The reviewer found problems; planning a fix".into()));
                        let fix = plan(engine, run, &goal).await?;
                        add_steps(engine, run, fix, Some("review"));
                    }
                    continue;
                }
            }
            break;
        }
        // A fix that broke the build where before only tests failed is undone,
        // and the next try starts from the better state.
        let previous = run.board.lock().unwrap().last_failure.clone();
        if let (true, Some(prev), Some(rev)) = (esc.revert_worse, previous.as_ref(), before.as_ref()) {
            if crate::failure::severity(&output) > crate::failure::severity(prev) && run.sandbox.reset_to(rev).await {
                engine.bus.emit(json!({"type": "note", "runId": run.id, "text": "That fix left things worse than before (the build broke), so it was undone. The next try starts from before it."}));
                output = format!("{prev}\n\nA fix was tried and undone: it broke the build. Its error was:\n{}", output.chars().take(1200).collect::<String>());
            }
        }
        if fixing.is_none() {
            fixing = Some((output.clone(), run.sandbox.head().await));
        }
        // Whoever wrote failing work gets a rest: the fix goes to someone else.
        if esc.enabled && run.pins.is_empty() {
            let mut t = run.tried.lock().unwrap();
            for m in done.iter().filter_map(|s| s.model.clone()) {
                if !t.contains(&m) {
                    t.push(m);
                }
            }
        }
        if run.attempt.load(Ordering::SeqCst) >= retries {
            bail!("The checks still fail after {retries} fix attempts.");
        }
        run.attempt.fetch_add(1, Ordering::SeqCst);
        run.board.lock().unwrap().last_failure = Some(output.clone());
        let extra = fix_context(engine, run, &output, esc.past_fixes);
        if agent {
            // The agent goes again with the failure in hand.
            let goal = format!("The checks failed after the changes so far. Find the cause and fix it, then run the checks again.\n\nOriginal task: {}\n\nFailure:\n{output}{extra}", run.task);
            add_steps(engine, run, vec![agent_step("s1", &goal)], Some("fix"));
        } else {
            set_state(engine, run, "planning", Some("Checks failed; planning a fix".into()));
            let fix = plan(engine, run, &format!("The checker failed. Plan the smallest fix.\n\nOriginal task: {}\n\nFailure:\n{output}{extra}", run.task)).await?;
            add_steps(engine, run, fix, Some("fix"));
        }
    }
    run.sandbox.checkpoint("ocadox: final changes").await;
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
        temperature: None,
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
                    temperature: None,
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
                "kind": {"type": "string", "enum": ["code", "reason", "vision", "fast", "write"]},
                "goal": {"type": "string"},
                "files": {"type": "array", "items": {"type": "string"}},
                "depends_on": {"type": "array", "items": {"type": "string"}},
            },
            "required": ["id", "kind", "goal", "files", "depends_on"],
        }}},
        "required": ["steps"],
    });
    let system = format!(
        "[[ocadox:plan]] You are the planner for a team of local models.\nSplit the task into at most {MAX_STEPS} small steps. Each step has one kind:\n- reason: investigate, debug, decide (no big edits)\n- code: write or edit code\n- vision: read an image or screenshot named in files\n- fast: docs, changelogs, small text\n- write: stories, lore, dialogue, store pages, marketing copy, longer writing\nName the files each step touches. Use depends_on for order. Prefer fewer, clearer steps.\nReply with JSON only: {{\"steps\": [{{\"id\": \"s1\", \"kind\": \"code\", \"goal\": \"...\", \"files\": [\"...\"], \"depends_on\": []}}]}}"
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
            temperature: None,
            reason: None,
            summary: None,
            checkpoint: None,
        });
    }
    Ok(out)
}

/// What a fixer gets besides the raw failure: the lines around each error,
/// and fixes that worked for failures like it before.
fn fix_context(engine: &Engine, run: &Run, output: &str, past: bool) -> String {
    let mut extra = String::new();
    let spots = crate::failure::brief(&run.sandbox.root(), output);
    if !spots.is_empty() {
        extra.push_str(&format!("\n\n{spots}"));
    }
    if past {
        let p = crate::failure::past_fixes(&engine.cfg.read().unwrap().state_dir(), output);
        if !p.is_empty() {
            extra.push_str(&format!("\n\n{p}"));
        }
    }
    extra
}

/// Agent mode's brief: the planning model reads the task and the outline
/// and says where to look, what to change and how to tell it's done.
async fn brief(engine: &Arc<Engine>, run: &Arc<Run>) -> Option<(String, String)> {
    let route = engine.router.route_with("plan", &run.pins).ok()?;
    let model = engine.model(&route.model).ok()?;
    engine.bus.emit(json!({"type": "route", "runId": run.id, "stepId": "brief", "kind": "plan", "model": route.model, "reason": route.reason, "candidates": route.candidates}));
    let system = "[[ocadox:brief]] You brief a coding agent before it starts. In at most 12 short lines say: which files to read first, what to change and where, and how to tell it's done (the test or command that proves it). No code, no preamble.";
    let user = {
        let b = run.board.lock().unwrap();
        format!("{}Task: {}\n\nProject outline:\n{}", crate::context::block(engine, &[]), run.task, if b.repo_map.is_empty() { "(empty project)" } else { &b.repo_map })
    };
    let msgs = vec![json!({"role": "system", "content": system}), json!({"role": "user", "content": user})];
    engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await.ok()?;
    let r = engine.chat_streaming(&model, &msgs, None, &run.id, "brief").await;
    engine.scheduler.release(&route.model);
    let text = r.ok()?.text;
    let text = regex::Regex::new(r"(?s)<think>.*?</think>").map(|re| re.replace_all(&text, "").trim().to_string()).unwrap_or(text);
    let text: String = text.lines().take(20).collect::<Vec<_>>().join("\n");
    if text.trim().is_empty() {
        return None;
    }
    engine.bus.emit(json!({"type": "note", "runId": run.id, "text": format!("Brief from {}:\n{text}", route.model)}));
    Some((route.model, text))
}

/// A different model than the ones that wrote it reads the change. The
/// problems it found, or None when it approves (or nobody else can review).
async fn review(engine: &Arc<Engine>, run: &Arc<Run>, done: &[Step]) -> Option<String> {
    let diff = run.sandbox.diff().await;
    if diff.trim().is_empty() {
        return None;
    }
    let authors: Vec<String> = done.iter().filter_map(|s| s.model.clone()).collect();
    let lang = run.lang.lock().unwrap().clone();
    let Some(route) = engine.router.escalate("reason", &run.pins, lang.as_deref(), &authors, false) else {
        engine.bus.emit(json!({"type": "note", "runId": run.id, "text": "No other model is free to review the change, so it's kept without a review."}));
        return None;
    };
    let model = engine.model(&route.model).ok()?;
    engine.bus.emit(json!({"type": "route", "runId": run.id, "stepId": "review", "kind": "reason", "model": route.model, "reason": "Reviews the change (it didn't write it)", "candidates": route.candidates}));
    let schema = json!({"type": "object", "properties": {"approve": {"type": "boolean"}, "problems": {"type": "array", "items": {"type": "string"}}}, "required": ["approve", "problems"]});
    let system = "[[ocadox:review]] You review a code change made by another model. Look only for real problems: bugs, parts of the task left undone, broken behaviour, security holes. Not style or naming. Reply with JSON only: {\"approve\": true, \"problems\": []}, or approve false with each problem as one short sentence naming the file.";
    let d: String = diff.chars().take(24_000).collect();
    let msgs = vec![json!({"role": "system", "content": system}), json!({"role": "user", "content": format!("Task: {}\n\nThe change:\n```diff\n{d}\n```", run.task)})];
    engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await.ok()?;
    let r = engine.chat_streaming(&model, &msgs, Some(schema), &run.id, "review").await;
    engine.scheduler.release(&route.model);
    let v = repair::json(&r.ok()?.text).ok()?.value;
    let problems: Vec<String> = v["problems"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(|x| x.trim().to_string())).filter(|p| !p.is_empty()).collect();
    if v["approve"].as_bool() != Some(false) || problems.is_empty() {
        engine.bus.emit(json!({"type": "note", "runId": run.id, "text": format!("{} reviewed the change and approved it.", route.model)}));
        return None;
    }
    engine.bus.emit(json!({"type": "note", "runId": run.id, "text": format!("{} reviewed the change and found {} problem(s); sending it back.", route.model, problems.len())}));
    Some(problems.iter().map(|p| format!("- {p}")).collect::<Vec<_>>().join("\n"))
}

/// Who does a step: a pinned model; for a step handed on after its model got
/// stuck, the one escalation picks (by default the biggest that fits); else
/// the best for the job in this language, leaving out the models whose work
/// failed earlier in the run while another of the same kind can do it.
fn route_step(engine: &Engine, run: &Run, step: &Step, handed_on: bool) -> Result<crate::router::Route> {
    if run.pins.contains_key(&step.kind) {
        return engine.router.route_with(&step.kind, &run.pins);
    }
    let lang = run.lang.lock().unwrap().clone();
    let tried = run.tried.lock().unwrap().clone();
    let esc = engine.cfg.read().unwrap().escalate.clone();
    if esc.enabled && !tried.is_empty() {
        if handed_on {
            if let Some(r) = engine.router.escalate(&step.kind, &run.pins, lang.as_deref(), &tried, esc.prefer_bigger) {
                return Ok(r);
            }
        }
        return engine.router.route_except(&step.kind, lang.as_deref(), &tried);
    }
    engine.router.route_lang(&step.kind, lang.as_deref())
}

/// The single step of agent mode: the whole task, routed to the best coder.
fn agent_step(id: &str, goal: &str) -> Step {
    serde_json::from_value(json!({"id": id, "kind": "code", "goal": goal, "files": [], "depends_on": []})).expect("a valid step")
}

/// Is this task writing (stories, lore, dialogue, store pages, copy) rather
/// than code? Then agent mode gives it to the best writer, not the best coder,
/// and doesn't run the tests over it.
pub fn is_writing(task: &str) -> bool {
    let t = format!(" {} ", task.to_lowercase().replace(|c: char| !c.is_alphanumeric() && c != '\'' && c != '.', " "));
    const WRITE: &[&str] = &[
        "lore", "story", "stories", "chapter", "chapters", "novel", "book", "manuscript", "short story", "dialogue", "dialog", "backstory", "poem", "poetry", "lyrics", "narrative", "flavor text", "flavour text",
        "store page", "steam page", "app store", "description", "blurb", "tagline", "slogan", "press release", "blog post", "article", "newsletter",
        "marketing copy", "ad copy", "copywriting", "trailer script", "quest text", "character bio", "bio", "caption", "captions", "pitch", "synopsis",
    ];
    const CODE: &[&str] = &[
        "function", "bug", "fix", "test", "tests", "compile", "refactor", "api", "class", "method", "endpoint", "crash", "error", "build", "implement",
        "component", "css", "html", "database", "query", "variable", ".rs", ".js", ".ts", ".py", ".php", ".java", ".cpp", ".go", ".json", "json",
    ];
    // Words match whole; file extensions match anywhere (data/dialogue.json).
    let has = |w: &&str| if w.starts_with('.') { t.contains(&format!("{w} ")) } else { t.contains(&format!(" {w} ")) };
    WRITE.iter().any(has) && !CODE.iter().any(has)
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
    // Steps whose parallel changes clashed run alone from then on.
    let mut solo: std::collections::HashSet<String> = Default::default();
    // How many times each step was handed to another model.
    let mut handed: std::collections::HashMap<String, u32> = Default::default();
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
            let r = route_step(engine, run, &s, handed.get(&s.id).is_some_and(|n| *n > 0))?;
            routed.push((s, r));
        }
        routed.sort_by(|a, b| engine.scheduler.swap_cost(&a.1.model).partial_cmp(&engine.scheduler.swap_cost(&b.1.model)).unwrap_or(std::cmp::Ordering::Equal));
        let (mut step, route) = routed.remove(0);
        let partners = partners(engine, run, &step, &route.model, &mut routed, &solo);
        engine.bus.emit(json!({"type": "route", "runId": run.id, "stepId": step.id, "kind": step.kind, "model": route.model, "reason": route.reason, "candidates": route.candidates}));
        step.model = Some(route.model.clone());
        step.adapter = route.adapter.clone();
        step.reason = Some(route.reason.clone());
        step.status = "loading".into();
        run.board.lock().unwrap().set_step(step.clone());
        if !partners.is_empty() {
            engine.bus.emit(json!({"type": "note", "runId": run.id, "text": format!("Running {} alongside {} on another model, since they touch different files.", partners.iter().map(|p| p.0.id.clone()).collect::<Vec<_>>().join(", "), step.id)}));
        }
        let side = futures_util::future::join_all(partners.into_iter().map(|(s, r)| side_step(engine, run, s, r)));

        let step_start = run.sandbox.head().await;
        let main = async { if crate::tournament::wanted(engine, run, &step) {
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
                    let mut s = step.clone();
                    s.status = "working".into();
                    run.board.lock().unwrap().set_step(s);
                    run.turn_cap.store(turn_cap(engine, run, &step, &route.model, handed.get(&step.id).copied().unwrap_or(0)), Ordering::SeqCst);
                    let r = specialist::work(engine, run, &step).await;
                    run.turn_cap.store(0, Ordering::SeqCst);
                    engine.scheduler.release(&route.model);
                    r
                }
            }
        } };
        let (result, side_results) = tokio::join!(main, side);
        if result.is_ok() {
            step.status = "working".into();
        }
        // Fold in the steps that ran alongside, after the main step's checkpoint below.
        let mut folded: Vec<(Step, Option<String>)> = vec![];
        for r in side_results {
            match r.map_err(|b| *b) {
                Ok((s, patch)) => folded.push((s, Some(patch))),
                Err((s, e)) if e.downcast_ref::<Stopped>().is_some() || e.downcast_ref::<crate::guard::OverBudget>().is_some() => {
                    run.board.lock().unwrap().set_step(s);
                    return Err(e);
                }
                Err((mut s, e)) => {
                    s.status = "failed".into();
                    s.summary = Some(e.to_string());
                    folded.push((s, None));
                }
            }
        }
        for (s, _) in &folded {
            solo.insert(s.id.clone());
        }
        match result {
            Ok(summary) => {
                step.summary = Some(summary);
                step.status = "done".into();
                crate::hooks::after_step(engine, run, &step.files).await;
                step.checkpoint = run.sandbox.checkpoint(&format!("ocadox {} ({}): {}", step.id, step.model.as_deref().unwrap_or(&route.model), step.goal)).await;
                done.push(step.clone());
                run.board.lock().unwrap().set_step(step.clone());
                // Look at what a UI step built, and have it fixed if something's off.
                crate::look::look_and_fix(engine, run, &step).await;
                fold_side(engine, run, std::mem::take(&mut folded), &mut done).await;
                continue;
            }
            Err(e) if e.downcast_ref::<Stopped>().is_some() || e.downcast_ref::<crate::guard::OverBudget>().is_some() => return Err(e),
            Err(e) => {
                let failed_model = step.model.clone().unwrap_or_else(|| route.model.clone());
                if run.checks.as_ref().is_some_and(|c| !c.is_empty()) || !engine.cfg.read().unwrap().checker.commands.is_empty() {
                    engine.history.record(&failed_model, &step.kind, false);
                    if let Some(l) = run.lang.lock().unwrap().clone() {
                        engine.history.record(&failed_model, &format!("{}:{l}", step.kind), false);
                    }
                }
                if let Some(next) = hand_on(engine, run, &step, &failed_model, handed.get(&step.id).copied().unwrap_or(0)) {
                    *handed.entry(step.id.clone()).or_default() += 1;
                    // The next model starts from where this step started, not from half-done (maybe broken) edits.
                    let undone = match &step_start {
                        Some(rev) => run.sandbox.reset_to(rev).await,
                        None => false,
                    };
                    engine.bus.emit(json!({"type": "note", "runId": run.id, "stepId": step.id, "text": format!("{failed_model} couldn't finish {} ({e}). Handing it to {next}{}.", step.id, if undone { ", starting again from before its changes" } else { "" })}));
                    let why: String = e.to_string().chars().take(400).collect();
                    step.goal = format!("{}\n\n(Another model, {failed_model}, tried this step first and stopped: {why}{})", step.goal, if undone { " Its changes were undone, so you start from the original files." } else { " Its changes are still in the files; check them first." });
                    step.status = "waiting".into();
                    step.model = None;
                    step.summary = None;
                    run.board.lock().unwrap().set_step(step);
                    fold_side(engine, run, folded, &mut done).await;
                    continue;
                }
                step.status = "failed".into();
                step.summary = Some(e.to_string());
            }
        }
        run.board.lock().unwrap().set_step(step);
        fold_side(engine, run, folded, &mut done).await;
    }
}

/// When a step failed: the model that takes it over, if escalation is on,
/// the step hasn't been handed on too often, and someone else can do it.
/// The failed model is added to the run's tried list either way.
fn hand_on(engine: &Engine, run: &Run, step: &Step, failed: &str, times: u32) -> Option<String> {
    let esc = engine.cfg.read().unwrap().escalate.clone();
    if !esc.enabled || run.mode == "ask" || run.pins.contains_key(&step.kind) {
        return None;
    }
    {
        let mut t = run.tried.lock().unwrap();
        if !t.iter().any(|m| m == failed) {
            t.push(failed.to_string());
        }
    }
    if times >= esc.max {
        return None;
    }
    let lang = run.lang.lock().unwrap().clone();
    let tried = run.tried.lock().unwrap().clone();
    engine.router.escalate(&step.kind, &run.pins, lang.as_deref(), &tried, esc.prefer_bigger).map(|r| r.model)
}

/// Turns the step's model gets before it's handed on: escalate.turns while
/// another model could take over, else its full share (0).
fn turn_cap(engine: &Engine, run: &Run, step: &Step, model: &str, times: u32) -> u32 {
    let esc = engine.cfg.read().unwrap().escalate.clone();
    if !esc.enabled || esc.turns == 0 || times >= esc.max || run.pins.contains_key(&step.kind) || run.agent.is_some() {
        return 0;
    }
    let lang = run.lang.lock().unwrap().clone();
    let mut tried = run.tried.lock().unwrap().clone();
    tried.push(model.to_string());
    if engine.router.escalate(&step.kind, &run.pins, lang.as_deref(), &tried, esc.prefer_bigger).is_some() {
        esc.turns
    } else {
        0
    }
}

/// Bring the parallel steps' changes into the run, one checkpoint each.
async fn fold_side(engine: &Arc<Engine>, run: &Arc<Run>, folded: Vec<(Step, Option<String>)>, done: &mut Vec<Step>) {
    for (mut s, patch) in folded {
        let Some(patch) = patch else {
            run.board.lock().unwrap().set_step(s);
            continue;
        };
        match run.sandbox.apply_patch(&patch).await {
            Ok(()) => {
                crate::hooks::after_step(engine, run, &s.files).await;
                s.checkpoint = run.sandbox.checkpoint(&format!("ocadox {} ({}): {}", s.id, s.model.as_deref().unwrap_or("?"), s.goal)).await;
                s.status = "done".into();
                done.push(s.clone());
                run.board.lock().unwrap().set_step(s.clone());
                crate::look::look_and_fix(engine, run, &s).await;
            }
            Err(e) => {
                // Its changes clashed: run it again on its own.
                s.status = "waiting".into();
                s.summary = None;
                run.board.lock().unwrap().set_step(s.clone());
                engine.bus.emit(json!({"type": "note", "runId": run.id, "text": format!("{}'s changes clashed with another step's ({e}), so it will run again on its own.", s.id)}));
            }
        }
    }
}

/// Steps that can work alongside `main`: different models, no shared files,
/// and they all fit in VRAM at once (or run on different machines).
fn partners(engine: &Arc<Engine>, run: &Arc<Run>, main: &Step, main_model: &str, routed: &mut Vec<(Step, crate::router::Route)>, solo: &std::collections::HashSet<String>) -> Vec<(Step, crate::router::Route)> {
    let (limit, conc) = {
        let c = engine.cfg.read().unwrap();
        (c.parallel_steps, engine.governor.limits.lock().unwrap().max_concurrency)
    };
    let room = limit.min(conc).saturating_sub(1);
    if room == 0 || !run.sandbox.is_worktree() || solo.contains(&main.id) || crate::tournament::wanted(engine, run, main) {
        return vec![];
    }
    let need = |id: &str| if engine.scheduler.is_resident(id) { 0.0 } else { engine.model(id).map(|m| crate::hw::vram::estimate(&m, None).total).unwrap_or(f64::MAX) };
    let pinned_on = |machine: &str, skip: &[&str]| -> f64 {
        let cfg = engine.cfg.read().unwrap();
        cfg.models.iter().filter(|m| m.resident && !skip.contains(&m.id.as_str()) && engine.scheduler.machine_of(&m.id) == machine).map(|m| crate::hw::vram::estimate(m, None).total).sum()
    };
    let files_of = |s: &Step| s.files.iter().map(|f| f.trim_start_matches("./").to_string()).collect::<std::collections::HashSet<_>>();
    let mut taken_files = files_of(main);
    let mut models = vec![main_model.to_string()];
    let mut out = vec![];
    let mut i = 0;
    while i < routed.len() && out.len() < room {
        let (s, r) = &routed[i];
        let fs = files_of(s);
        let declares = !fs.is_empty() || matches!(s.kind.as_str(), "reason" | "vision");
        let ok = declares
            && !(main.files.is_empty() && !matches!(main.kind.as_str(), "reason" | "vision"))
            && fs.is_disjoint(&taken_files)
            && !models.contains(&r.model)
            && !solo.contains(&s.id)
            && !crate::tournament::wanted(engine, run, s)
            && {
                // Everything that would run at once, per machine, must fit together.
                let mut all: Vec<&str> = models.iter().map(String::as_str).collect();
                all.push(&r.model);
                let mut machines: Vec<String> = all.iter().map(|m| engine.scheduler.machine_of(m)).collect();
                machines.sort();
                machines.dedup();
                machines.iter().all(|mc| {
                    let on: Vec<&str> = all.iter().copied().filter(|m| engine.scheduler.machine_of(m) == *mc).collect();
                    on.iter().map(|m| need(m)).sum::<f64>() + pinned_on(mc, &on) <= engine.scheduler.budget_on(mc)
                })
            };
        if ok {
            let (s, r) = routed.remove(i);
            taken_files.extend(files_of(&s));
            models.push(r.model.clone());
            out.push((s, r));
        } else {
            i += 1;
        }
    }
    out
}

/// One step in its own worktree, alongside the main one. Returns the step
/// and its changes as a patch against the run's current state.
async fn side_step(engine: &Arc<Engine>, run: &Arc<Run>, mut step: Step, route: crate::router::Route) -> std::result::Result<(Step, String), Box<(Step, anyhow::Error)>> {
    engine.bus.emit(json!({"type": "route", "runId": run.id, "stepId": step.id, "kind": step.kind, "model": route.model, "reason": format!("{} (in parallel)", route.reason), "candidates": route.candidates}));
    step.model = Some(route.model.clone());
    step.adapter = route.adapter.clone();
    step.reason = Some(route.reason.clone());
    step.status = "loading".into();
    run.board.lock().unwrap().set_step(step.clone());
    let sandbox = match run.sandbox.child(&format!("{}-par", step.id)).await {
        Ok(s) => s,
        Err(e) => return Err(Box::new((step, e))),
    };
    let mut child = Run::new(run.id.clone(), run.task.clone(), sandbox, engine.bus.clone(), true);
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
        dst.messages = src.messages.clone();
        dst.repo_map = src.repo_map.clone();
        dst.last_failure = src.last_failure.clone();
    }
    let child = Arc::new(child);
    let r = async {
        engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await?;
        let mut s = step.clone();
        s.status = "working".into();
        run.board.lock().unwrap().set_step(s);
        // Stop with the parent run.
        let stopper = {
            let (parent, kid) = (run.clone(), child.clone());
            tokio::spawn(async move {
                loop {
                    if parent.stop.load(Ordering::SeqCst) {
                        kid.stop.store(true, Ordering::SeqCst);
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            })
        };
        let w = specialist::work(engine, &child, &step).await;
        stopper.abort();
        engine.scheduler.release(&route.model);
        let summary = w?;
        child.sandbox.checkpoint(&format!("ocadox {} ({}): {}", step.id, route.model, step.goal)).await;
        let patch = child.sandbox.diff().await;
        anyhow::Ok((summary, patch))
    }
    .await;
    // Notes it left go to the run's board.
    let new_notes: Vec<String> = {
        let had = run.board.lock().unwrap().notes.len();
        child.board.lock().unwrap().notes.iter().skip(had).cloned().collect()
    };
    run.board.lock().unwrap().notes.extend(new_notes);
    run.tokens_in.fetch_add(child.tokens_in.load(Ordering::SeqCst), Ordering::SeqCst);
    run.tokens_out.fetch_add(child.tokens_out.load(Ordering::SeqCst), Ordering::SeqCst);
    child.sandbox.discard().await;
    match r {
        Ok((summary, patch)) => {
            step.summary = Some(summary);
            Ok((step, patch))
        }
        Err(e) => Err(Box::new((step, e))),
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
    let lang = run.lang.lock().unwrap().clone();
    let record = |m: &str, kind: &str, passed: bool| {
        h.record(m, kind, passed);
        if let Some(l) = &lang {
            h.record(m, &format!("{kind}:{l}"), passed);
        }
    };
    if ok {
        for s in steps {
            if let Some(m) = &s.model {
                record(m, &s.kind, true);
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
                record(m, &s.kind, false);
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
/// The one thing a quiet run shows: how it ended, what changed, whether the
/// checks passed, and any commands it skipped because it doesn't ask.
async fn quiet_summary(engine: &Engine, run: &Run) {
    let diff = if run.mode == "build" { run.sandbox.diff().await } else { String::new() };
    let files = diff.lines().filter(|l| l.starts_with("diff --git ")).count();
    let added = diff.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count();
    let removed = diff.lines().filter(|l| l.starts_with('-') && !l.starts_with("---")).count();
    let checked = run.checks.as_ref().is_some_and(|c| !c.is_empty()) || !engine.cfg.read().unwrap().checker.commands.is_empty();
    let skipped = run.sandbox.refused.lock().unwrap().clone();
    let error = run.error.lock().unwrap().clone();
    engine.bus.emit(json!({"type": "quiet-done", "runId": run.id, "task": run.task.lines().next().unwrap_or(""), "state": run.state(), "error": error,
        "files": files, "added": added, "removed": removed, "checked": checked, "skipped": skipped}));
}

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

    // Log finished tasks so `ocadox bench mine` and the night shift can replay them.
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
    if let Some(w) = run.agent.as_deref().filter(|a| ["done", "failed", "stopped"].contains(&state) && crate::workers::is_worker(engine, a)) {
        crate::workers::log_job(engine, w, &run.id, &run.task, state);
    }
    engine.bus.emit(json!({"type": "run", "runId": run.id, "state": state, "task": run.task, "detail": detail, "replay": run.is_replay}));
}

#[cfg(test)]
mod writing_tests {
    use super::is_writing;

    #[test]
    fn tells_writing_from_code() {
        assert!(is_writing("Write lore for the five Aehelgard factions in docs/lore.md"));
        assert!(is_writing("write the steam page description for Block Worlds"));
        assert!(is_writing("Dialogue for the village NPCs"));
        assert!(!is_writing("fix the bug in the dialogue system"));
        assert!(!is_writing("write the NPC dialogue into data/dialogue.json"));
        assert!(!is_writing("add a greeting module"));
    }
}
