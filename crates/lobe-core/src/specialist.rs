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
    let specs = tools::specs(&mcp);
    let rspecs = tools::repair_specs(&specs);
    let names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();

    let mut messages = vec![
        json!({"role": "system", "content": system_prompt(run, &tools::describe(&specs))}),
        json!({"role": "user", "content": first_message(engine, run, step, model.vision)}),
    ];
    let schema = json!({
        "type": "object",
        "properties": {"tool": {"type": "string", "enum": names}, "args": {"type": "object"}},
        "required": ["tool", "args"],
    });

    let system_text = messages[0]["content"].as_str().unwrap_or("").to_string();
    let restored = engine.slot_restore(&model, &system_text, &run.id).await;
    let mut saved = restored;

    let mut bad = 0;
    let max_turns = engine.cfg.read().unwrap().max_turns;
    let budget = engine.cfg.read().unwrap().budget.clone();
    let mut watch = crate::guard::Watch::new(&budget);
    for _ in 0..max_turns {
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

        let reply = engine.chat_streaming(&model, &messages, Some(schema.clone()), &run.id, &step.id).await?;
        *transcript = messages.clone();
        transcript.push(json!({"role": "assistant", "content": reply.text}));
        if !saved {
            engine.slot_save(&model, &system_text, &run.id).await;
            saved = true;
        }
        match repair::tool_call(&reply.text, &rspecs) {
            Err(e) => {
                bad += 1;
                engine.bus.emit(json!({"type": "repair", "runId": run.id, "stepId": step.id, "model": model_id, "error": e.to_string()}));
                if bad >= MAX_BAD_REPLIES {
                    bail!("{model_id} couldn't produce a valid tool call after {MAX_BAD_REPLIES} tries.");
                }
                messages.push(json!({"role": "assistant", "content": reply.text}));
                messages.push(json!({"role": "user", "content": format!(
                    "Your last reply was not a valid tool call: {e}\nReply with exactly one JSON object and nothing else, for example:\n{{\"tool\": \"read_file\", \"args\": {{\"path\": \"README.md\"}}}}"
                )}));
            }
            Ok((tool, args, repaired)) => {
                bad = 0;
                if repaired {
                    engine.bus.emit(json!({"type": "repair", "runId": run.id, "stepId": step.id, "model": model_id, "error": "Fixed malformed JSON in the reply", "fixed": true}));
                }
                messages.push(json!({"role": "assistant", "content": json!({"tool": tool, "args": args}).to_string()}));
                if (tool == "write_file" || tool == "edit_file") && engine.cfg.read().unwrap().doubt.enabled {
                    note_doubts(engine, run, step, &model_id, &args, &reply);
                }
                if tool == "finish" {
                    return Ok(args.get("summary").and_then(Value::as_str).unwrap_or("Done.").to_string());
                }
                let (ok, result) = tools::call(engine, run, &mcp, &tool, &args).await;
                engine.bus.emit(json!({"type": "tool", "runId": run.id, "stepId": step.id, "tool": tool, "args": preview(&args), "ok": ok, "result": result.chars().take(600).collect::<String>()}));
                let mut content = format!("{}{result}", if ok { format!("Result of {tool}:\n") } else { format!("{tool} failed:\n") });
                let changed = ok && (tool == "write_file" || tool == "edit_file");
                match watch.observe(&format!("{tool} {}", Value::Object(args.clone())), changed, &result) {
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
                messages.push(json!({"role": "user", "content": content}));
            }
        }
    }
    bail!("{model_id} used all {max_turns} turns without finishing the step.")
}

/// The system prompt holds only what's the same for every step of a project:
/// the team preamble, the tools, the rules and the project outline. Keeping it
/// stable lets backends reuse the processed prompt (and lets Lobe save it to
/// disk for llama.cpp), so a model doesn't re-read the repo for every step.
fn system_prompt(run: &Run, tools: &str) -> String {
    let b = run.board.lock().unwrap();
    format!(
        "You are one part of a team of local models working on a software project.\n\nTools:\n{tools}\nRules:\n- Reply with exactly ONE JSON object: {{\"tool\": \"<name>\", \"args\": {{...}}}}. No prose, no code fences.\n- Read a file before editing it. Prefer edit_file for small changes, write_file for new files.\n- Stay inside this step. Leave notes for later steps with the note tool.\n- When the step is done, call finish with a short summary.\n\nProject outline:\n{}\n",
        if b.repo_map.is_empty() { "(empty project)" } else { &b.repo_map }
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
    let text = {
        let b = run.board.lock().unwrap();
        format!(
            "Your role: {}. {role}\n\nStep goal: {}\nFiles to touch: {}\n\n{}{design}{}\nStart on step {}.",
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
