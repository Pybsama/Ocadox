//! One lobe working on one step: a short tool-calling loop.
//!
//! Every reply is a single JSON object {"tool": ..., "args": ...}. When the
//! backend supports it, output is constrained to that shape; when the model
//! still slips, the repair layer fixes it or tells the model what was wrong.

use crate::board::Step;
use crate::engine::Engine;
use crate::run::Run;
use crate::{budget, repair, tools};
use anyhow::{bail, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::sync::Arc;

const MAX_BAD_REPLIES: u32 = 3;
/// How many times a step that says it's done is sent back by failing checks.
const MAX_VERIFY: u32 = 3;

pub async fn work(engine: &Engine, run: &Arc<Run>, step: &Step) -> Result<String> {
    let mut transcript: Vec<Value> = vec![];
    let r = work_inner(engine, run, step, &mut transcript).await;
    if !run.is_replay {
        engine.ledger.transcript(&run.id, &step.id, &json!({
            "run": run.id, "step": step.id, "kind": step.kind, "goal": step.goal,
            "model": step.model, "adapter": step.adapter, "files": step.files,
            "ok": r.is_ok(), "summary": r.as_ref().map(|s| s.clone()).unwrap_or_else(|e| e.to_string()),
            "messages": transcript,
        }));
    }
    r
}

async fn work_inner(engine: &Engine, run: &Arc<Run>, step: &Step, transcript: &mut Vec<Value>) -> Result<String> {
    let model_id = step.model.clone().unwrap_or_default();
    let model = engine.model(&model_id)?;
    let mcp = engine.mcp_clients();
    // A custom agent gets only the tools it allows, and its own instructions.
    let agent = run.agent.as_deref().and_then(|n| crate::agents::get(engine, n));
    let mut specs = tools::specs(&mcp, &format!("{}\n{}", run.task, step.goal));
    if let Some(a) = &agent {
        specs.retain(|s| a.allows(&tools::canonical(&s.name, &serde_json::Map::new()).0));
    }
    // Media tools only when they can work: models set up, a vision model on.
    if !crate::media::ready(engine, "image") {
        specs.retain(|s| s.name != "make_image");
    }
    if !crate::media::ready(engine, "video") {
        specs.retain(|s| s.name != "make_video");
    }
    if !crate::art::available(engine) {
        specs.retain(|s| s.name != "paint" && s.name != "paint_video" && s.name != "promo");
    }
    if !run.agent.as_deref().is_some_and(|a| crate::workers::is_worker(engine, a)) {
        specs.retain(|s| s.name != "remember" && s.name != "desk");
    }
    // Offline: no hosted connections.
    if engine.offline.load(std::sync::atomic::Ordering::SeqCst) {
        let hosted: Vec<String> = mcp.iter().filter(|c| c.hosted).map(|c| format!("{}.", c.name)).collect();
        specs.retain(|s| !hosted.iter().any(|h| s.name.starts_with(h.as_str())));
    }
    if !crate::web::available(engine) {
        specs.retain(|s| s.name != "web_read" && s.name != "web_search");
    }
    if !crate::audio::voice_ready(engine) {
        specs.retain(|s| s.name != "speak");
    }
    if !crate::audio::music_ready(engine) {
        specs.retain(|s| s.name != "make_music");
    }
    if !crate::audio::ffmpeg_ready() {
        specs.retain(|s| s.name != "mix_audio");
    }
    if engine.router.route("vision").is_err() {
        specs.retain(|s| s.name != "see");
    }
    let with_agent = |sys: String| match &agent {
        Some(a) if !a.prompt.is_empty() => format!("{sys}
You are the {} agent. Your instructions:
{}
", a.name, a.prompt),
        _ => sys,
    };
    let rspecs = tools::repair_specs(&specs);
    let mut names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();
    names.extend(rspecs.iter().map(|r| r.0.clone()).filter(|n| !specs.iter().any(|s| &s.name == n)));
    let defs = tools::definitions(&specs);
    // Native tool calls when the model and its server support them (like
    // OpenCode); otherwise one JSON object per reply, repaired when it slips.
    let mut native = engine.native_tools(&model);

    let mut messages = vec![
        json!({"role": "system", "content": with_agent(system_prompt(run, &tools::describe(&specs), native))}),
        json!({"role": "user", "content": first_message(engine, run, step, model.vision)}),
    ];
    let schema = json!({
        "type": "object",
        "properties": {"tool": {"type": "string", "enum": names}, "args": {"type": "object"}},
        "required": ["tool", "args"],
    });
    let verify = should_verify(engine, run, step);
    let mut verify_tries = 0;

    let mut system_text = messages[0]["content"].as_str().unwrap_or("").to_string();
    let restored = engine.slot_restore(&model, &system_text, &run.id).await;
    let mut saved = restored;

    let mut bad = 0;
    // The agent owns the whole task, so it gets more room than one step of a plan.
    let max_turns = agent.as_ref().and_then(|a| a.steps).unwrap_or_else(|| engine.cfg.read().unwrap().max_turns * if run.style == "agent" { 3 } else { 1 });
    // With another model waiting to take over, this one gets a shorter go.
    let cap = run.turn_cap.load(std::sync::atomic::Ordering::SeqCst);
    let max_turns = if cap > 0 { max_turns.min(cap) } else { max_turns };
    let budget = engine.cfg.read().unwrap().budget.clone();
    let mut watch = crate::guard::Watch::new(&budget);
    for turn in 0..max_turns {
        run.check_stopped()?;
        if let Some(why) = crate::guard::over_budget(run, &budget) {
            return Err(crate::guard::OverBudget(why).into());
        }
        if budget::needs_compaction(&messages, model.ctx) {
            if let Some(text) = budget::middle_text(&messages) {
                let summary = engine.summarize(&text).await?;
                messages = budget::replace_middle(&messages, &summary);
                engine.bus.emit(json!({"type": "note", "runId": run.id, "text": format!("Compacted {model_id}'s context to stay inside its window.")}));
            }
        }

        let reply = match engine
            .chat_streaming_tools(&model, &messages, (!native).then(|| schema.clone()), native.then(|| defs.clone()), step.temperature.or(agent.as_ref().and_then(|a| a.temperature)), &run.id, &step.id)
            .await
        {
            Ok(r) => r,
            Err(e) if native && no_tool_support(&e.to_string()) => {
                // This model (or its server) can't take tool definitions: text mode from here on.
                engine.mark_no_native_tools(&model_id);
                native = false;
                system_text = with_agent(system_prompt(run, &tools::describe(&specs), false));
                messages[0] = json!({"role": "system", "content": system_text});
                engine.bus.emit(json!({"type": "note", "runId": run.id, "stepId": step.id, "text": format!("{model_id} doesn't support native tool calls, so it gets them as text instead.")}));
                continue;
            }
            Err(e) if unreadable_tool_call(&e.to_string()) => {
                // The server couldn't parse the model's tool call (Ollama's
                // "error parsing tool call"): that's a bad reply, not a dead step.
                bad += 1;
                engine.bus.emit(json!({"type": "repair", "runId": run.id, "stepId": step.id, "model": model_id, "error": format!("The model server couldn't read {model_id}'s tool call; asking again")}));
                if bad >= MAX_BAD_REPLIES {
                    bail!("{model_id} couldn't produce a valid tool call after {MAX_BAD_REPLIES} tries.");
                }
                if native && bad >= 2 {
                    // Twice in a row: tools as text for the rest of this step, where Ocadox repairs the JSON itself.
                    native = false;
                    system_text = with_agent(system_prompt(run, &tools::describe(&specs), false));
                    messages[0] = json!({"role": "system", "content": system_text});
                    engine.bus.emit(json!({"type": "note", "runId": run.id, "stepId": step.id, "text": format!("{model_id}'s tool calls keep coming out unreadable, so it gets the tools as text for the rest of this step.")}));
                } else {
                    messages.push(json!({"role": "user", "content": "Your last tool call couldn't be read: its arguments weren't valid JSON. Call the tool again with the arguments as one valid JSON object, and nothing else in the call."}));
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        *transcript = messages.clone();
        transcript.push(json!({"role": "assistant", "content": reply.text, "tool_calls": reply.tool_calls.iter().map(|c| json!({"name": c.name, "args": c.args})).collect::<Vec<_>>()}));
        if !saved {
            engine.slot_save(&model, &system_text, &run.id).await;
            saved = true;
        }

        // This turn's calls: native ones, or one parsed (and repaired) from the text.
        let mut calls: Vec<(String, String, serde_json::Map<String, Value>)> = reply
            .tool_calls
            .iter()
            .map(|c| (c.id.clone(), c.name.replace("__", "."), c.args.as_object().cloned().unwrap_or_default()))
            .collect();
        let mut in_text = false;
        let mut final_answer: Option<String> = None;
        if calls.is_empty() {
            match repair::tool_call(&reply.text, &rspecs) {
                Ok((tool, args, repaired)) => {
                    if repaired {
                        engine.bus.emit(json!({"type": "repair", "runId": run.id, "stepId": step.id, "model": model_id, "error": "Fixed malformed JSON in the reply", "fixed": true}));
                    }
                    calls.push((format!("call_{turn}"), tool, args));
                    in_text = true;
                }
                // With native tools, a plain answer means "done", as in OpenCode.
                Err(_) if native && !strip_think(&reply.text).trim().is_empty() => final_answer = Some(strip_think(&reply.text).trim().to_string()),
                Err(e) => {
                    bad += 1;
                    engine.bus.emit(json!({"type": "repair", "runId": run.id, "stepId": step.id, "model": model_id, "error": e.to_string()}));
                    if bad >= MAX_BAD_REPLIES {
                        bail!("{model_id} couldn't produce a valid tool call after {MAX_BAD_REPLIES} tries.");
                    }
                    messages.push(json!({"role": "assistant", "content": reply.text}));
                    messages.push(json!({"role": "user", "content": if native {
                        "Use one of the tools to keep working, or reply with a short summary if the task is done.".to_string()
                    } else {
                        format!("Your last reply was not a valid tool call: {e}\nReply with exactly one JSON object and nothing else, for example:\n{{\"tool\": \"read\", \"args\": {{\"path\": \"README.md\"}}}}")
                    }}));
                    continue;
                }
            }
        }
        bad = 0;

        if let Some(summary) = final_answer {
            messages.push(json!({"role": "assistant", "content": reply.text}));
            match finish_check(engine, run, step, verify, &mut verify_tries, &model_id).await {
                Some(feedback) => {
                    messages.push(json!({"role": "user", "content": feedback}));
                    continue;
                }
                None => return Ok(summary.chars().take(1500).collect()),
            }
        }

        // Record the assistant turn in the protocol it used.
        if native && !in_text {
            let tc: Vec<Value> = calls.iter().map(|(id, name, args)| json!({"id": id, "type": "function", "function": {"name": name.replace('.', "__"), "arguments": Value::Object(args.clone()).to_string()}})).collect();
            messages.push(json!({"role": "assistant", "content": reply.text, "tool_calls": tc}));
        } else {
            let (tool, args) = (&calls[0].1, &calls[0].2);
            messages.push(json!({"role": "assistant", "content": json!({"tool": tool, "args": args}).to_string()}));
            calls.truncate(1);
        }

        let mut text_results: Vec<String> = vec![];
        let mut sent_back = false;
        for (id, tool, args) in &calls {
            let (canon, _) = tools::canonical(tool, args);
            let result_msg = |content: String| if native && !in_text { json!({"role": "tool", "tool_call_id": id, "name": tool.replace('.', "__"), "content": content}) } else { json!({"role": "user", "content": content}) };
            if canon == "finish" {
                let summary = args.get("summary").and_then(Value::as_str).unwrap_or("Done.").to_string();
                match finish_check(engine, run, step, verify, &mut verify_tries, &model_id).await {
                    Some(feedback) => {
                        if native && !in_text {
                            messages.push(result_msg(feedback));
                        } else {
                            text_results.push(feedback);
                        }
                        sent_back = true;
                        continue;
                    }
                    None => return Ok(summary),
                }
            }
            if (canon == "write" || canon == "edit") && engine.cfg.read().unwrap().doubt.enabled {
                note_doubts(engine, run, step, &model_id, args, &reply);
            }
            let (ok, result) = match &agent {
                Some(a) if !a.allows(&canon) => (false, format!("The {} agent can't use {canon}. Its tools are: {}.", a.name, specs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", "))),
                _ => tools::call(engine, run, &mcp, tool, args, Some(&model_id)).await,
            };
            engine.bus.emit(json!({"type": "tool", "runId": run.id, "stepId": step.id, "tool": canon, "args": preview(args), "ok": ok, "result": result.chars().take(600).collect::<String>()}));
            let mut content = format!("{}{result}", if ok { if in_text || !native { format!("Result of {tool}:\n") } else { String::new() } } else { format!("{tool} failed:\n") });
            let changed = ok && (canon == "write" || canon == "edit");
            match watch.observe(&format!("{canon} {}", Value::Object(args.clone())), changed, &result) {
                crate::guard::Verdict::Fine => {}
                crate::guard::Verdict::Nudge(t) => {
                    engine.bus.emit(json!({"type": "stuck", "runId": run.id, "stepId": step.id, "model": model_id, "text": t, "stopped": false}));
                    content.push_str(&format!("\n\n{t}"));
                }
                crate::guard::Verdict::Stop(t) => {
                    engine.bus.emit(json!({"type": "stuck", "runId": run.id, "stepId": step.id, "model": model_id, "text": t, "stopped": true}));
                    bail!("{t}");
                }
            }
            if native && !in_text {
                messages.push(result_msg(content));
            } else {
                text_results.push(content);
            }
        }
        if !text_results.is_empty() {
            messages.push(json!({"role": "user", "content": text_results.join("\n\n")}));
        }
        let _ = sent_back;
    }
    bail!("{model_id} used all {max_turns} turns without finishing.")
}

/// Before a step may finish: run the checks if it has to pass them. Returns
/// what to tell the model when it must keep going.
async fn finish_check(engine: &Engine, run: &Run, step: &Step, verify: bool, tries: &mut u32, model_id: &str) -> Option<String> {
    if !verify || *tries >= MAX_VERIFY {
        return None;
    }
    let failure = checks_fail(engine, run, step).await?;
    *tries += 1;
    engine.bus.emit(json!({"type": "note", "runId": run.id, "stepId": step.id, "text": format!("{model_id} said it was done, but the checks fail (try {} of {MAX_VERIFY}); sending it back.", *tries)}));
    // Reading a long file now starts at the error (see tools::read).
    run.board.lock().unwrap().last_failure = Some(failure.clone());
    let spots = crate::failure::brief(&run.sandbox.root(), &failure);
    let spots = if spots.is_empty() { String::new() } else { format!("\n{spots}\n") };
    Some(format!("Not done yet: the checks fail.\n\n{failure}\n{spots}Find the cause, fix it, run the checks again, and finish when they pass."))
}

/// The server got a tool call from the model it couldn't parse.
fn unreadable_tool_call(err: &str) -> bool {
    let e = err.to_lowercase();
    e.contains("error parsing tool call") || e.contains("failed to parse tool call") || e.contains("invalid tool call") || (e.contains("tool call") && e.contains("invalid character"))
}

/// The server's way of saying a model can't take tool definitions.
fn no_tool_support(err: &str) -> bool {
    let e = err.to_lowercase();
    e.contains("does not support tools") || e.contains("doesn't support tools") || (e.contains("tool") && (e.contains("not supported") || e.contains("unsupported") || e.contains("--jinja")))
}

fn strip_think(t: &str) -> String {
    regex::Regex::new(r"(?s)<think>.*?</think>").map(|re| re.replace_all(t, "").to_string()).unwrap_or_else(|_| t.to_string())
}

/// Whether this step must pass the checks before it can finish: always in
/// agent mode; in plan mode, the last coding step still to go.
fn should_verify(engine: &Engine, run: &Run, step: &Step) -> bool {
    if step.kind != "code" || checks(engine, run).is_empty() {
        return false;
    }
    if run.style == "agent" {
        return true;
    }
    let b = run.board.lock().unwrap();
    !b.steps.iter().any(|s| s.id != step.id && s.kind == "code" && matches!(s.status.as_str(), "waiting" | "working"))
}

fn checks(engine: &Engine, run: &Run) -> Vec<String> {
    run.checks.clone().unwrap_or_else(|| engine.cfg.read().unwrap().checker.commands.clone())
}

/// Run the checks in the step's folder; the failure text if any fails.
async fn checks_fail(engine: &Engine, run: &Run, step: &Step) -> Option<String> {
    for cmd in checks(engine, run) {
        let (r, _) = run.sandbox.command(&cmd, 600, true).await;
        let text = format!("{}\n{}", r.out, r.err).trim().to_string();
        let tail: String = text.chars().rev().take(2500).collect::<Vec<_>>().into_iter().rev().collect();
        engine.bus.emit(json!({"type": "check", "runId": run.id, "stepId": step.id, "command": cmd, "ok": r.code == 0, "output": tail}));
        if r.code != 0 {
            return Some(format!("$ {cmd} (exit {})\n{tail}", r.code));
        }
    }
    None
}

/// The system prompt holds only what's the same for every step of a project:
/// the team preamble, the tools, the rules and the project outline. Keeping it
/// stable lets backends reuse the processed prompt (and lets Ocadox save it to
/// disk for llama.cpp), so a model doesn't re-read the repo for every step.
fn system_prompt(run: &Run, tools: &str, native: bool) -> String {
    let b = run.board.lock().unwrap();
    let mut scope = if run.style == "agent" { "You own the whole task. Keep going (read, edit, run the checks, fix) until it's done." } else { "Stay inside this step. Leave notes for later steps with the note tool." }.to_string();
    if !run.scope.is_empty() {
        let f = crate::folders::describe(&run.scope);
        scope.push_str(&format!("\n- This task is limited to {f}. Read anything in the project, but only change files inside {f}: changes anywhere else are refused or undone."));
    }
    let outline = if b.repo_map.is_empty() { "(empty project)" } else { &b.repo_map };
    if native {
        // The tools arrive as real definitions; the prompt only says how to work.
        return format!(
            "You are a coding agent, one of a team of local models working on a software project. You work by calling tools.\n\nHow to work:\n- {scope}\n- Look before you change: read a file before editing it; use glob and grep to find things.\n- Prefer edit for changes to part of a file, write for new files.\n- You can call several tools at once when they don't depend on each other.\n- Check your work: run the tests with shell and read the result. Fix what fails.\n- When you're stuck, use subagent to ask a teammate model instead of guessing.\n- When it's done and the checks pass, reply with a short summary and no tool calls.\n\nProject outline:\n{outline}\n"
        );
    }
    format!(
        "You are one part of a team of local models working on a software project.\n\nTools:\n{tools}\nRules:\n- Reply with exactly ONE JSON object: {{\"tool\": \"<name>\", \"args\": {{...}}}}. No prose, no code fences.\n- Read a file before editing it. Prefer edit for small changes, write for new files.\n- {scope}\n- Check your work: run the tests with shell and read the result. Fix what fails before you finish.\n- When you're stuck, use subagent to get help from a teammate model instead of guessing.\n- When it's done, call finish with a short summary.\n\nProject outline:\n{outline}\n"
    )
}

fn first_message(engine: &Engine, run: &Run, step: &Step, vision: bool) -> Value {
    let role = match step.kind.as_str() {
        "code" => "You write and edit code. Make the smallest correct change. Match the existing style.",
        "reason" => "You investigate and decide. Read code, run safe commands, and leave clear notes for the coders. Edit only when the step asks for it.",
        "vision" => "You read images (screenshots, mockups) and describe exactly what is there so others can build it. Leave notes.",
        "fast" => "You do quick writing jobs: docs, changelogs, commit messages, small summaries.",
        _ => "You complete the step.",
    };
    // UI steps follow the project's design brief.
    let design = if crate::look::is_ui_step(step) { crate::design::for_coder(engine).map(|d| format!("{d}\n\n")).unwrap_or_default() } else { String::new() };
    let cmds = checks(engine, run);
    let checking = if cmds.is_empty() { String::new() } else { format!("Check your work with: {} (run it any time; Ocadox runs it again when you call finish).\n", cmds.join(" && ")) };
    let helpers = crate::helpers::available(engine, step.model.as_deref().unwrap_or(""));
    let helpers = if helpers.is_empty() { String::new() } else { format!("Teammates you can ask with the subagent tool:\n{helpers}\n") };
    let skills = crate::skills::menu(engine);
    let text = {
        let b = run.board.lock().unwrap();
        format!(
            "Your role: {}. {role}\n\nStep goal: {}\nFiles to touch: {}\n{checking}{helpers}{skills}\n{}{design}{}\nStart on step {}.",
            step.kind,
            step.goal,
            if step.files.is_empty() { "none named".to_string() } else { step.files.join(", ") },
            crate::context::block(engine, &step.files),
            b.brief(&step.id),
            step.id
        )
    };
    if step.kind != "vision" || !vision {
        return Value::String(text);
    }
    let mut parts = vec![json!({"type": "text", "text": text})];
    let root = run.sandbox.root();
    for f in &step.files {
        let ext = f.rsplit('.').next().unwrap_or("").to_lowercase();
        if !["png", "jpg", "jpeg", "webp", "gif"].contains(&ext.as_str()) {
            continue;
        }
        let Ok(p) = tools::resolve(&root, f) else { continue };
        if let Ok(bytes) = std::fs::read(&p) {
            if bytes.len() < 8_000_000 {
                let mime = if ext == "jpg" { "image/jpeg".to_string() } else { format!("image/{ext}") };
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                parts.push(json!({"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{b64}")}}));
            }
        }
    }
    Value::Array(parts)
}

fn preview(args: &serde_json::Map<String, Value>) -> Value {
    let mut o = args.clone();
    for v in o.values_mut() {
        if let Value::String(s) = v {
            if s.chars().count() > 200 {
                *s = format!("{}…", s.chars().take(200).collect::<String>());
            }
        }
    }
    Value::Object(o)
}

/// Remember how sure the model was about each line it just wrote, and tell the UI
/// which ones fall below its threshold.
fn note_doubts(engine: &Engine, run: &Run, step: &Step, model: &str, args: &serde_json::Map<String, Value>, reply: &crate::backends::ChatResult) {
    let Some(path) = args.get("path").and_then(Value::as_str) else { return };
    let Some(lines) = crate::doubt::lines_from_reply(&reply.text, &reply.logprobs) else { return };
    let t = engine.calibration.threshold(model, engine.cfg.read().unwrap().doubt.threshold);
    let flagged: Vec<&str> = lines.iter().filter(|l| l.p < t && !l.text.trim().is_empty()).map(|l| l.text.as_str()).collect();
    let rec = json!({
        "step": step.id, "model": model, "path": path,
        "lines": lines.iter().take(400).map(|l| json!([l.text, (l.p * 1000.0).round() / 1000.0])).collect::<Vec<_>>(),
    });
    run.doubts.lock().unwrap().push(rec);
    if !flagged.is_empty() {
        engine.bus.emit(json!({"type": "doubt", "runId": run.id, "stepId": step.id, "model": model, "path": path, "lines": flagged, "threshold": t}));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn knows_an_unreadable_tool_call() {
        assert!(super::unreadable_tool_call("ollama returned an error (500) for gpt-oss:20b: error parsing tool call: invalid character 'W' looking for beginning of value"));
        assert!(!super::unreadable_tool_call("connection refused"));
        assert!(!super::unreadable_tool_call("model does not support tools"));
    }
}
