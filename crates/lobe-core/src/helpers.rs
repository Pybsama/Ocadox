//! The `subagent` tool: an agent hands a question to another of your local models.
//!
//! This is how the brain works in agent mode. The agent doing the task is
//! usually the coder; when it needs to think something through it asks the
//! reasoner, when it needs to see a screenshot or mockup it asks the vision
//! model, and quick writing goes to the fast model. Like OpenCode's subagents,
//! a helper gets its own short loop with read-only tools (read, glob, grep,
//! lookup, find_code, docs) to look around before it answers; its answer goes
//! back into the agent's loop. Models without native tool calls answer once
//! from the files they're given.
//!
//! The agent's own model is let go while the helper works, so the two never
//! have to fit in VRAM at the same time.

use crate::engine::Engine;
use crate::run::Run;
use anyhow::{bail, Result};
use base64::Engine as _;
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub const LOBES: &[(&str, &str)] = &[
    ("reason", "think a problem through: debugging, design, why something fails"),
    ("vision", "look at images and screenshots named in files"),
    ("fast", "quick writing: docs, messages, summaries"),
    ("plan", "break a large job into an order of work"),
];

/// One line per helper the agent can call right now, for its first message.
pub fn available(engine: &Engine, caller: &str) -> String {
    LOBES
        .iter()
        .filter_map(|(lobe, what)| {
            let r = engine.router.route(lobe).ok()?;
            (r.model != caller).then(|| format!("- {lobe} ({}): {what}", r.model))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn ask(engine: &Engine, run: &Arc<Run>, caller: Option<&str>, args: &Map<String, Value>) -> Result<String> {
    let get = |keys: &[&str]| keys.iter().find_map(|k| args.get(*k).and_then(Value::as_str)).unwrap_or("").trim().to_string();
    let lobe = Some(get(&["agent", "lobe"]).to_lowercase()).filter(|l| !l.is_empty()).unwrap_or_else(|| "reason".into());
    let question = get(&["prompt", "question"]);
    if question.is_empty() {
        bail!("Say what the subagent should find out in \"prompt\".");
    }
    if !LOBES.iter().any(|(l, _)| *l == lobe) {
        bail!("\"agent\" is one of: {}.", LOBES.iter().map(|l| l.0).collect::<Vec<_>>().join(", "));
    }
    let route = engine.router.route(&lobe)?;
    let model = engine.model(&route.model)?;

    // What the helper sees: the question, the files named, images for vision.
    let root = run.sandbox.root();
    let files: Vec<String> = args.get("files").and_then(Value::as_array).map(|a| a.iter().filter_map(|f| f.as_str().map(String::from)).collect()).unwrap_or_default();
    let mut text = format!("Task the team is working on: {}\n\nQuestion from {}: {question}\n", run.task.lines().next().unwrap_or(""), caller.unwrap_or("a teammate"));
    let mut images = vec![];
    let mut budget = 30_000usize;
    for f in files.iter().take(6) {
        let Ok(p) = crate::tools::resolve(&root, f) else { continue };
        let ext = f.rsplit('.').next().unwrap_or("").to_lowercase();
        if ["png", "jpg", "jpeg", "webp", "gif"].contains(&ext.as_str()) {
            if model.vision {
                if let Ok(b) = std::fs::read(&p) {
                    if b.len() < 8_000_000 {
                        let mime = if ext == "jpg" { "image/jpeg".to_string() } else { format!("image/{ext}") };
                        images.push(json!({"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&b))}}));
                    }
                }
            }
            continue;
        }
        if let Ok(body) = std::fs::read_to_string(&p) {
            let cut: String = body.chars().take(budget.min(12_000)).collect();
            budget = budget.saturating_sub(cut.len());
            text.push_str(&format!("\n--- {f} ---\n{cut}\n"));
        }
    }
    let content = if images.is_empty() {
        Value::String(text)
    } else {
        let mut parts = vec![json!({"type": "text", "text": text})];
        parts.extend(images);
        Value::Array(parts)
    };
    let native = engine.native_tools(&model);
    let mut messages = vec![
        json!({"role": "system", "content": if native {
            "[[lobe:helper]] You are helping another local model on your team with a software task. You can read and search the project with your tools (you can't change anything). Look at what you need, then answer the question directly and concretely: name files, functions and lines. Keep the answer under 300 words, and reply without tool calls when you give it."
        } else {
            "[[lobe:helper]] You are helping another local model on your team with a software task. Answer the question directly and concretely: name files, functions and lines when you can. You can't run tools; work from what you're given. Keep it under 300 words."
        }}),
        json!({"role": "user", "content": content}),
    ];

    engine.bus.emit(json!({"type": "helper", "runId": run.id, "lobe": lobe, "model": route.model, "caller": caller, "question": question.chars().take(200).collect::<String>()}));
    let same = caller == Some(route.model.as_str());
    // Let go of the caller's model so the helper can load if they don't fit together.
    if let (Some(c), false) = (caller, same) {
        engine.scheduler.release(c);
    }
    let result = async {
        if !same {
            engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await?;
        }
        let r = look_around(engine, run, &model, &mut messages, native).await;
        if !same {
            engine.scheduler.release(&route.model);
        }
        r
    }
    .await;
    if let (Some(c), false) = (caller, same) {
        engine.scheduler.acquire(c, None).await?;
    }
    let answer = result?;
    let answer = regex::Regex::new(r"(?s)<think>.*?</think>").map(|re| re.replace_all(&answer, "").trim().to_string()).unwrap_or(answer);
    Ok(format!("{} ({}) says:\n{answer}", lobe, route.model))
}

/// Tools a subagent may use: they only look.
const READ_ONLY: &[&str] = &["read", "glob", "grep", "lookup", "find_code", "docs"];
const HELPER_TURNS: usize = 8;

/// The helper's loop: read-only tool calls until it answers in words.
async fn look_around(engine: &Engine, run: &Arc<Run>, model: &crate::config::ModelSpec, messages: &mut Vec<Value>, native: bool) -> Result<String> {
    let defs = crate::tools::definitions_for(READ_ONLY);
    for turn in 0..HELPER_TURNS {
        run.check_stopped()?;
        let last = turn + 1 == HELPER_TURNS;
        let tools = (native && !last).then(|| defs.clone());
        let r = engine.chat_streaming_tools(model, messages, None, tools, &run.id, "helper").await?;
        if r.tool_calls.is_empty() {
            return Ok(r.text);
        }
        let tc: Vec<Value> = r.tool_calls.iter().map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.args.to_string()}})).collect();
        messages.push(json!({"role": "assistant", "content": r.text, "tool_calls": tc}));
        for c in &r.tool_calls {
            let args = c.args.as_object().cloned().unwrap_or_default();
            let (canon, _) = crate::tools::canonical(&c.name, &args);
            let (ok, out) = if READ_ONLY.contains(&canon.as_str()) {
                Box::pin(crate::tools::call(engine, run, &[], &c.name, &args, None)).await
            } else {
                (false, format!("{} isn't available to a subagent; it can only look (read, glob, grep, lookup, find_code, docs).", c.name))
            };
            engine.bus.emit(json!({"type": "tool", "runId": run.id, "stepId": "helper", "tool": canon, "args": Value::Object(args.clone()), "ok": ok, "result": out.chars().take(300).collect::<String>()}));
            messages.push(json!({"role": "tool", "tool_call_id": c.id, "name": c.name, "content": out}));
        }
        if turn + 2 == HELPER_TURNS {
            messages.push(json!({"role": "user", "content": "That's enough looking. Give your answer now, without tool calls."}));
        }
    }
    Ok("(The helper didn't give an answer.)".into())
}
