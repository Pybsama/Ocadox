//! The `ask` tool: an agent asks another of your local models for help.
//!
//! This is how the brain works in agent mode. The agent doing the task is
//! usually the coder; when it needs to think something through it asks the
//! reasoner, when it needs to see a screenshot or mockup it asks the vision
//! model, and quick writing goes to the fast model. Each helper answers once,
//! with no tools, and its answer goes back into the agent's loop.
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
    let lobe = args.get("lobe").and_then(Value::as_str).unwrap_or("reason").trim().to_lowercase();
    let question = args.get("question").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if question.is_empty() {
        bail!("Say what you want to know in \"question\".");
    }
    if !LOBES.iter().any(|(l, _)| *l == lobe) {
        bail!("\"lobe\" is one of: {}.", LOBES.iter().map(|l| l.0).collect::<Vec<_>>().join(", "));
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
    let messages = [
        json!({"role": "system", "content": "[[lobe:helper]] You are helping another local model on your team with a software task. Answer the question directly and concretely: name files, functions and lines when you can. You can't run tools; work from what you're given. Keep it under 300 words."}),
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
        let r = engine.chat_streaming(&model, &messages, None, &run.id, "helper").await;
        if !same {
            engine.scheduler.release(&route.model);
        }
        r
    }
    .await;
    if let (Some(c), false) = (caller, same) {
        engine.scheduler.acquire(c, None).await?;
    }
    let answer = result?.text;
    let answer = regex::Regex::new(r"(?s)<think>.*?</think>").map(|re| re.replace_all(&answer, "").trim().to_string()).unwrap_or(answer);
    Ok(format!("{} ({}) says:\n{answer}", lobe, route.model))
}
