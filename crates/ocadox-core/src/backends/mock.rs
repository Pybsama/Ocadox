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

        let reply = if system.contains("[[ocadox:judge]]") {
            json!({"winner": 2, "why": "Attempt 2 is shorter and handles the empty name."}).to_string()
        } else if system.contains("[[ocadox:look]]") {
            look(&last_user)
        } else if system.contains("[[ocadox:doctor]]") {
            let call = if last_user.contains("README") { json!({"tool": "read_file", "args": {"path": "README.md"}}) } else { json!({"tool": "search", "args": {"pattern": "TODO", "path": "src"}}) };
            // The tiny demo model wraps its calls in chatter, like small models do.
            if model.model.contains("1.5b") || model.id.contains("1.5b") {
                format!("Sure! Here you go: {}", call.to_string().replace('"', "'"))
            } else {
                call.to_string()
            }
        } else if system.contains("[[ocadox:pick]]") {
            pick(&last_user)
        } else if system.contains("[[ocadox:brief]]") {
            "Read ocadox-demo/main.rs first. Add greet() there and a test next to it. Done when the tests pass.".to_string()
        } else if system.contains("[[ocadox:review]]") {
            review(&last_user)
        } else if system.contains("[[ocadox:plan]]") {
            plan(&last_user)
        } else if system.contains("[[ocadox:read]]") {
            let page = last_user.split("Page text:\n").nth(1).unwrap_or("");
            match page.lines().find(|l| l.to_lowercase().contains("install")) {
                Some(l) => format!("The page says: {l}"),
                None => "NONE".to_string(),
            }
        } else if system.contains("[[ocadox:helper]]") {
            "The failure comes from the greeting being upper-cased; return it as written.".to_string()
        } else if system.contains("[[ocadox:see]]") {
            "A small round gold coin with a star in the middle, on a transparent background.".to_string()
        } else if system.contains("[[ocadox:commit]]") {
            "Add a greeting module\n\nAdds greet() with a test, and a short changelog entry.".to_string()
        } else if system.contains("[[ocadox:compact]]") {
            "Earlier steps listed the project files and wrote the first draft. Nothing failed.".to_string()
        } else {
            let context = format!("{system}\n{}", messages.get(1).map(text_of).unwrap_or_default());
            act(&context, &last_user, turn, &model.model)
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
        let logprobs = if opts.logprobs { mock_logprobs(&reply) } else { vec![] };
        // Offered native tools: the scripted move comes back as a real tool call.
        if opts.tools.is_some() {
            if let Ok(p) = crate::repair::json(&reply) {
                if let Some(name) = p.value["tool"].as_str() {
                    let call = super::ToolCall { id: format!("call_{turn}"), name: name.to_string(), args: p.value["args"].clone() };
                    return Ok(ChatResult { text: String::new(), tokens: n, seconds: start.elapsed().as_secs_f64(), logprobs, tool_calls: vec![call] });
                }
            }
        }
        Ok(ChatResult { text: reply, tokens: n, seconds: start.elapsed().as_secs_f64(), logprobs, tool_calls: vec![] })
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

/// The first review of a task finds a problem; the next one approves.
fn review(prompt: &str) -> String {
    static SEEN: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);
    let key = prompt.lines().next().unwrap_or("").to_string();
    let n = {
        let mut g = SEEN.lock().unwrap();
        let c = g.get_or_insert_with(HashMap::new).entry(key).or_insert(0);
        *c += 1;
        *c
    };
    if n == 1 {
        json!({"approve": false, "problems": ["ocadox-demo/main.rs: greet() has no test for an empty name."]}).to_string()
    } else {
        json!({"approve": true, "problems": []}).to_string()
    }
}

/// The first look at a page finds a problem; the next one is happy.
fn look(prompt: &str) -> String {
    static SEEN: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);
    // The prompt arrives as JSON (text plus images); key on the task line only.
    let key = prompt.split("Task: ").nth(1).and_then(|t| t.split("\\n").next()).unwrap_or(prompt).to_string();
    let n = {
        let mut g = SEEN.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        let c = m.entry(key).or_insert(0);
        *c += 1;
        *c
    };
    if n == 1 {
        json!({"ok": false, "score": 52, "issues": [
            {"problem": "The heading is dark grey on a dark background and is hard to read.", "fix": "Make the heading text light and larger."},
            {"problem": "The button has no padding and touches the text above it.", "fix": "Give the button padding and a margin above it."}
        ]}).to_string()
    } else {
        json!({"ok": true, "score": 84, "issues": []}).to_string()
    }
}

/// Comparing pages: the second attempt wins.
fn pick(prompt: &str) -> String {
    let n: usize = Regex::new(r"come (\d+) screenshots").unwrap().captures(prompt).and_then(|c| c[1].parse().ok()).unwrap_or(2);
    let scores: Vec<u32> = (0..n).map(|i| if i == 1 { 86 } else { 70 - 6 * i as u32 }).collect();
    json!({"scores": scores, "winner": 2, "why": "Attempt 2 has the clearest heading and follows the brief's colors."}).to_string()
}

fn is_ui_task(prompt: &str) -> bool {
    Regex::new(r"(?i)\b(ui|page|site|website|html|screen|landing|layout|design|frontend)\b").unwrap().is_match(prompt)
}

fn plan(prompt: &str) -> String {
    if prompt.contains("The checker failed") {
        return json!({"steps": [
            {"id": "f1", "kind": "code", "goal": "Add the missing ocadox-demo/NOTES.md the checker asked for", "files": ["ocadox-demo/NOTES.md"], "depends_on": []}
        ]})
        .to_string();
    }
    let ui = is_ui_task(prompt);
    // Plan review: honour "skip the changelog".
    let skip_log = Regex::new(r"(?is)person reviewing the plan said:.*(skip|drop|no|without).*changelog").unwrap().is_match(prompt);
    let mut steps = vec![
        json!({"id": "s1", "kind": "reason", "goal": "Look at the project and decide where the new code goes", "files": [], "depends_on": []}),
        if ui {
            json!({"id": "s2", "kind": "code", "goal": "Build the page", "files": ["ocadox-demo/index.html"], "depends_on": ["s1"]})
        } else {
            json!({"id": "s2", "kind": "code", "goal": "Write the main module", "files": ["ocadox-demo/main.rs"], "depends_on": ["s1"]})
        },
        json!({"id": "s3", "kind": "code", "goal": "Write a test for the main module", "files": ["ocadox-demo/main_test.rs"], "depends_on": ["s2"]}),
        json!({"id": "s4", "kind": "fast", "goal": "Write a short changelog entry", "files": ["ocadox-demo/CHANGELOG.md"], "depends_on": ["s2"]}),
    ];
    if skip_log {
        steps.retain(|s| s["kind"] != "fast");
    }
    if Regex::new(r"(?i)screenshot|mockup|image").unwrap().is_match(prompt) {
        steps.insert(1, json!({"id": "v1", "kind": "vision", "goal": "Read the screenshot and list the UI elements to build", "files": [], "depends_on": []}));
    }
    // Brains love wrapping JSON in prose and fences; the repair layer handles it.
    format!("Here's the plan:\n```json\n{}\n```", serde_json::to_string_pretty(&json!({"steps": steps})).unwrap())
}

fn act(system: &str, last_user: &str, turn: usize, model: &str) -> String {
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
        if goal.starts_with("Answer the question") {
            return json!({"tool": "finish", "args": {"summary": "The demo code lives in ocadox-demo/: main.rs holds ocadox_demo(), which builds the greeting, and main_test.rs tests it. Nothing else in the project calls it yet."}}).to_string();
        }
        return json!({"tool": "finish", "args": {"summary": format!("Decided: new code goes in ocadox-demo/. ({goal})")}}).to_string();
    }
    let none = file.is_empty() || file == "none named";
    // Fixing what the demo's checker asked for (agent mode names no files).
    if none && goal.contains("ocadox-demo/NOTES.md") && turn == 1 {
        return json!({"tool": "write_file", "args": {"path": "ocadox-demo/NOTES.md", "content": "# Notes\n\nAdded because this project's checks expect it.\n"}}).to_string();
    }
    // Agent mode: the whole task in one go, the module and then its test.
    // It also adds the NOTES.md this project's checks want, as a model that
    // read the project's lessons would.
    if none && !goal.contains("ocadox-demo/NOTES.md") && !goal.starts_with("Answer the question") && (1..=3).contains(&turn) {
        let (path, content) = match turn {
            1 => ("ocadox-demo/main.rs", format!("// {goal}\npub fn ocadox_demo(name: &str) -> String {{\n    format!(\"hello, {{name}}\")\n}}\n")),
            2 => ("ocadox-demo/main_test.rs", "use super::ocadox_demo;\n\n#[test]\nfn greets() {\n    assert_eq!(ocadox_demo(\"ada\"), \"hello, ada\");\n}\n".to_string()),
            _ => ("ocadox-demo/NOTES.md", format!("# Notes\n\n{goal}: the greeting is in main.rs, tested in main_test.rs.\n")),
        };
        return json!({"tool": "write_file", "args": {"path": path, "content": content}}).to_string();
    }
    if !file.is_empty() && file != "none named" && turn == 1 {
        let content = if file.ends_with(".html") {
            page(goal.starts_with("Fix these visual problems"), model, system)
        } else if file.ends_with(".md") {
            format!("# Notes\n\nWritten by an Ocadox demo run: {goal}.\n")
        } else {
            format!("// {goal}\npub fn ocadox_demo(name: &str) -> String {{\n    let greeting = format!(\"hello, {{name}}\");\n    return greeting.to_uppercase();\n}}\n")
        };
        return json!({"tool": "write_file", "args": {"path": file, "content": content}}).to_string();
    }
    // A night-shift model has "learned" that this project wants a NOTES.md.
    if model.contains("night") && turn == 2 && !file.ends_with(".md") {
        return json!({"tool": "write_file", "args": {"path": "ocadox-demo/NOTES.md", "content": "# Notes\n\nAdded up front, as this project's checks expect.\n"}}).to_string();
    }
    json!({"tool": "finish", "args": {"summary": format!("Done: {goal}{}", if file.is_empty() || file == "none named" { String::new() } else { format!(" ({file})") })}}).to_string()
}

/// The demo page: the first version has the problems the reviewer will spot.
fn page(fixed: bool, model: &str, context: &str) -> String {
    // Each model has its own idea of a page; a design brief's accent wins.
    let palette = ["#ffe45c", "#7fe0c8", "#ff9db5", "#9fb7ff"];
    let k = model.bytes().fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize)) % palette.len();
    let accent = Regex::new(r"(?i)accent:\s*(#[0-9a-f]{6})").unwrap().captures(context).map(|c| c[1].to_string()).unwrap_or_else(|| palette[k].to_string());
    let align = if k.is_multiple_of(2) { "center" } else { "start" };
    let (h1, btn) = if fixed {
        ("color:#ece6d8;font-size:44px", "padding:12px 22px;margin-top:20px;border-radius:6px")
    } else {
        ("color:#2b3a73;font-size:30px", "padding:0;margin-top:0;border-radius:0")
    };
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Hello</title>
<style>
  body {{ margin:0; min-height:100vh; display:grid; place-items:{align}; background:#152048; font-family:system-ui,sans-serif; }}
  main {{ max-width:520px; padding:32px; }}
  h1 {{ margin:0 0 12px; {h1}; }}
  p {{ color:#a6aed0; font-size:18px; line-height:1.5; margin:0; }}
  button {{ display:inline-block; {btn}; border:0; background:{accent}; color:#2a1f00; font-size:16px; font-weight:600; }}
</style></head>
<body><main>
  <h1>Hello from a local model</h1>
  <p>This page was planned, written and checked by models running on your own GPU.</p>
  <button>Say hello</button>
</main></body></html>
"#
    )
}

/// Pretend log probabilities: confident everywhere except on lines that
/// contain "return", which the demo model is "unsure" about.
fn mock_logprobs(reply: &str) -> Vec<(String, f64)> {
    let mut out = vec![];
    // Lines inside the JSON reply are separated by an escaped newline (backslash, n).
    let parts: Vec<&str> = reply.split_inclusive("\\n").collect();
    for part in parts {
        let lp = if part.contains("return") { -1.6 } else { -0.05 };
        let chars: Vec<char> = part.chars().collect();
        for chunk in chars.chunks(4) {
            out.push((chunk.iter().collect::<String>(), lp));
        }
    }
    out
}

/// A pretend embedding: hashed bag of words, so similar texts land close.
pub fn embed(text: &str) -> Vec<f32> {
    let mut v = vec![0f32; 64];
    for w in crate::search::terms(text) {
        let h = crate::symbols::fnv(w.as_bytes());
        v[(h % 64) as usize] += 1.0;
    }
    v
}

/// A pretend completion: finish the current line plausibly.
pub fn complete(prefix: &str) -> String {
    let line = prefix.rsplit('\n').next().unwrap_or("");
    if line.trim_start().starts_with("fn ") || line.trim_start().starts_with("pub fn ") {
        "(a: i32, b: i32) -> i32 {\n    a + b\n}".into()
    } else if line.trim_start().starts_with("def ") {
        "(a, b):\n    return a + b".into()
    } else if line.trim().is_empty() {
        "// TODO".into()
    } else {
        ";".into()
    }
}
