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
    let model_id = step.model.clone().unwrap_or_default();
    let model = engine.model(&model_id)?;
    let mcp = engine.mcp_clients();
    let specs = tools::specs(&mcp);
    let rspecs = tools::repair_specs(&specs);
    let names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();

    let mut messages = vec![
        json!({"role": "system", "content": system_prompt(step, &tools::describe(&specs))}),
        json!({"role": "user", "content": first_message(run, step, model.vision)}),
    ];
    let schema = json!({
        "type": "object",
        "properties": {"tool": {"type": "string", "enum": names}, "args": {"type": "object"}},
        "required": ["tool", "args"],
    });

    let mut bad = 0;
    let max_turns = engine.cfg.read().unwrap().max_turns;
    for _ in 0..max_turns {
        run.check_stopped()?;
        if budget::needs_compaction(&messages, model.ctx) {
            if let Some(text) = budget::middle_text(&messages) {
                let summary = engine.summarize(&text).await?;
                messages = budget::replace_middle(&messages, &summary);
                engine.bus.emit(json!({"type": "note", "runId": run.id, "text": format!("Compacted {model_id}'s context to stay inside its window.")}));
            }
        }

        let reply = engine.chat_streaming(&model, &messages, Some(schema.clone()), &run.id, &step.id).await?;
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
                if tool == "finish" {
                    return Ok(args.get("summary").and_then(Value::as_str).unwrap_or("Done.").to_string());
                }
                let (ok, result) = tools::call(run, &mcp, &tool, &args).await;
                engine.bus.emit(json!({"type": "tool", "runId": run.id, "stepId": step.id, "tool": tool, "args": preview(&args), "ok": ok, "result": result.chars().take(600).collect::<String>()}));
                messages.push(json!({"role": "user", "content": format!("{}{result}", if ok { format!("Result of {tool}:\n") } else { format!("{tool} failed:\n") })}));
            }
        }
    }
    bail!("{model_id} used all {max_turns} turns without finishing the step.")
}

fn system_prompt(step: &Step, tools: &str) -> String {
    let role = match step.kind.as_str() {
        "code" => "You write and edit code. Make the smallest correct change. Match the existing style.",
        "reason" => "You investigate and decide. Read code, run safe commands, and leave clear notes for the coders. Edit only when the step asks for it.",
        "vision" => "You read images (screenshots, mockups) and describe exactly what is there so others can build it. Leave notes.",
        "fast" => "You do quick writing jobs: docs, changelogs, commit messages, small summaries.",
        _ => "You complete the step.",
    };
    format!(
        "You are one part of a team of local models working on a software project.\nYour role: {}. {role}\n\nStep goal: {}\nFiles to touch: {}\n\nTools:\n{tools}\nRules:\n- Reply with exactly ONE JSON object: {{\"tool\": \"<name>\", \"args\": {{...}}}}. No prose, no code fences.\n- Read a file before editing it. Prefer edit_file for small changes, write_file for new files.\n- Stay inside this step. Leave notes for later steps with the note tool.\n- When the step is done, call finish with a short summary.\n",
        step.kind,
        step.goal,
        if step.files.is_empty() { "none named".to_string() } else { step.files.join(", ") }
    )
}

fn first_message(run: &Run, step: &Step, vision: bool) -> Value {
    let text = {
        let b = run.board.lock().unwrap();
        format!(
            "{}\nProject outline:\n{}\n\nStart on step {}.",
            b.brief(&step.id),
            if b.repo_map.is_empty() { "(empty project)" } else { &b.repo_map },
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
