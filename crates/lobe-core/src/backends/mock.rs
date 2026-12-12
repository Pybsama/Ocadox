//! A scripted backend for demo mode and tests. No GPU or model needed, but it
//! walks every path a real run takes: planning, routing to different lobes, a
//! malformed tool call that has to be repaired, a command that needs approval,
//! a failed check, and the fix that follows.

use super::{ChatOpts, ChatResult};
use crate::config::ModelSpec;
use anyhow::Result;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Simulated VRAM per loaded model (read by the hardware monitor in demo mode).
pub static MOCK_VRAM: Mutex<Option<HashMap<String, f64>>> = Mutex::new(None);

pub struct MockBackend;

fn text_of(m: &Value) -> String {
    match &m["content"] {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl MockBackend {
    pub async fn chat(&self, model: &ModelSpec, messages: &[Value], opts: ChatOpts) -> Result<ChatResult> {
        let system = messages.first().map(text_of).unwrap_or_default();
        let last_user = messages.iter().rev().find(|m| m["role"] == "user").map(text_of).unwrap_or_default();
        let turn = messages.iter().filter(|m| m["role"] == "assistant").count();

        let reply = if system.contains("[[lobe:plan]]") {
            plan(&last_user)
        } else if system.contains("[[lobe:compact]]") {
            "Earlier steps listed the project files and wrote the first draft. Nothing failed.".to_string()
        } else {
            act(&system, &last_user, turn)
        };
        let start = Instant::now();
        let rate = model.tok_s.unwrap_or(40.0).max(10.0);
        let mut n = 0;
        for piece in reply.split_inclusive(char::is_whitespace) {
            n += 1;
            if let Some(f) = &opts.on_token {
                f(piece);
            }
            tokio::time::sleep(Duration::from_secs_f64(1.0 / rate)).await;
        }
        Ok(ChatResult { text: reply, tokens: n, seconds: start.elapsed().as_secs_f64() })
    }

    pub async fn load(&self, model: &ModelSpec) -> Result<()> {
        let gb = model.file_gb.unwrap_or(4.0);
        tokio::time::sleep(Duration::from_secs_f64((0.4 + gb / 12.0).min(2.5))).await;
        MOCK_VRAM.lock().unwrap().get_or_insert_with(HashMap::new).insert(model.id.clone(), gb + 0.6);
        Ok(())
    }

    pub async fn unload(&self, model: &ModelSpec) -> Result<()> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Some(m) = MOCK_VRAM.lock().unwrap().as_mut() {
            m.remove(&model.id);
        }
        Ok(())
    }
}

fn plan(prompt: &str) -> String {
    if prompt.contains("The checker failed") {
        return json!({"steps": [
            {"id": "f1", "kind": "code", "goal": "Add the missing lobe-demo/NOTES.md the checker asked for", "files": ["lobe-demo/NOTES.md"], "depends_on": []}
        ]})
        .to_string();
    }
    let mut steps = vec![
        json!({"id": "s1", "kind": "reason", "goal": "Look at the project and decide where the new code goes", "files": [], "depends_on": []}),
        json!({"id": "s2", "kind": "code", "goal": "Write the main module", "files": ["lobe-demo/main.rs"], "depends_on": ["s1"]}),
        json!({"id": "s3", "kind": "code", "goal": "Write a test for the main module", "files": ["lobe-demo/main_test.rs"], "depends_on": ["s2"]}),
        json!({"id": "s4", "kind": "fast", "goal": "Write a short changelog entry", "files": ["lobe-demo/CHANGELOG.md"], "depends_on": ["s2"]}),
    ];
    if Regex::new(r"(?i)screenshot|\bui\b|image|design").unwrap().is_match(prompt) {
        steps.insert(1, json!({"id": "v1", "kind": "vision", "goal": "Read the screenshot and list the UI elements to build", "files": [], "depends_on": []}));
    }
    // Brains love wrapping JSON in prose and fences; the repair layer handles it.
    format!("Here's the plan:\n```json\n{}\n```", serde_json::to_string_pretty(&json!({"steps": steps})).unwrap())
}

fn act(system: &str, last_user: &str, turn: usize) -> String {
    let goal = Regex::new(r"Step goal: (.+)").unwrap().captures(system).map(|c| c[1].trim().to_string()).unwrap_or_default();
    let files = Regex::new(r"Files to touch: (.+)").unwrap().captures(system).map(|c| c[1].to_string()).unwrap_or_default();
    let file = files.split(',').next().unwrap_or("").trim().to_string();
    let is_reason = system.contains("Your role: reason");

    if last_user.contains("was not a valid tool call") {
        return json!({"tool": "list_files", "args": {"path": "."}}).to_string();
    }
    if turn == 0 {
        // Deliberately sloppy: single quotes and trailing commas.
        return "Sure! {'tool': 'list_files', 'args': {'path': '.',},}".to_string();
    }
    if is_reason {
        if turn == 1 {
            return json!({"tool": "run_command", "args": {"command": "git status --short"}}).to_string();
        }
        return json!({"tool": "finish", "args": {"summary": format!("Decided: new code goes in lobe-demo/. ({goal})")}}).to_string();
    }
    if !file.is_empty() && file != "none named" && turn == 1 {
        let content = if file.ends_with(".md") {
            format!("# Notes\n\nWritten by a Lobe demo run: {goal}.\n")
        } else {
            format!("// {goal}\npub fn lobe_demo() -> &'static str {{\n    \"hello from a local model\"\n}}\n")
        };
        return json!({"tool": "write_file", "args": {"path": file, "content": content}}).to_string();
    }
    json!({"tool": "finish", "args": {"summary": format!("Done: {goal}{}", if file.is_empty() || file == "none named" { String::new() } else { format!(" ({file})") })}}).to_string()
}
