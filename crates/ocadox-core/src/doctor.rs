//! The model doctor: does each model actually work as an agent here?
//!
//! For every turned-on model it checks:
//!   - the backend is up and has the model
//!   - the context window the server really uses (Ollama falls back to 4096
//!     tokens unless told otherwise; llama.cpp uses what -c says), compared
//!     with what the config asks for
//!   - whether it can make Ocadox's tool calls: two short probes, scored as
//!     clean, fixable by the repair layer, or broken
//!   - real speed in tokens per second
//!   - known problems with its family (Qwen2.5 models often fail tool calls)
//!
//! Results go to `.ocadox/doctor.json` and the app shows them per model.

use crate::backends::ChatOpts;
use crate::config::ModelSpec;
use crate::engine::Engine;
use crate::repair::{self, ToolSpec};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const PROBES: [(&str, &str, &str); 2] = [
    ("Read the file README.md.", "read_file", "README.md"),
    ("Find every place the text TODO appears in the src folder.", "search", "TODO"),
];

/// Families with known agent problems, by model name.
pub fn known_issues(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    if n.contains("qwen2.5") || n.contains("qwen2:") {
        return Some("Qwen2.5 models often break tool calls in agent loops. A Qwen3-class model of the same size does much better.");
    }
    if n.contains("deepseek-coder:") || n.contains("codellama") {
        return Some("An older coding model without tool-call training. Fine for completion, weak as an agent.");
    }
    None
}

fn short_ctx(ctx: u64) -> Option<String> {
    (ctx < 16_384).then(|| format!("The config gives it {ctx} tokens of context. Agents need at least 16k, ideally 32k: the prompt, tools, files and history all share it."))
}

/// Room for the reply. Thinking models (gpt-oss, DeepSeek-R1, Qwen3 in
/// thinking mode) reason before they answer, and that counts too: with only a
/// couple of hundred tokens they never reach the tool call.
const PROBE_TOKENS: u32 = 2048;

/// The answer without its reasoning, closed or cut off.
fn without_thinking(text: &str) -> String {
    let t = regex::Regex::new(r"(?s)<think>.*?</think>").map(|re| re.replace_all(text, "").to_string()).unwrap_or_else(|_| text.to_string());
    match t.find("<think>") {
        Some(i) => t[..i].to_string(),
        None => t,
    }
}

fn probe_prompt() -> String {
    "[[ocadox:doctor]] You are a coding agent. Reply with exactly one tool call as JSON: {\"tool\": \"<name>\", \"args\": {...}}.\nTools:\n- read_file: Read a file. args: {\"path\": \"src/main.rs\"}\n- search: Search file contents with a regular expression. args: {\"pattern\": \"fn login\", \"path\": \".\"}\n- finish: End with a summary. args: {\"summary\": \"...\"}\nReply with the JSON only.".into()
}

/// Score one reply: 2 clean, 1 needed repair, 0 broken.
pub fn score_reply(text: &str, want_tool: &str, want_arg: &str) -> u8 {
    let specs: Vec<(String, ToolSpec)> = ["read_file", "search", "finish"].iter().map(|t| (t.to_string(), ToolSpec { required: vec![] })).collect();
    let strict = serde_json::from_str::<Value>(text.trim()).ok();
    match repair::tool_call(text, &specs) {
        Ok((tool, args, _)) if tool == want_tool && args.values().any(|v| v.as_str().map(|s| s.contains(want_arg)).unwrap_or(false)) => {
            let clean = strict.map(|j| j["tool"] == want_tool).unwrap_or(false);
            if clean {
                2
            } else {
                1
            }
        }
        _ => 0,
    }
}

/// The context size the server is really using for this model, when it says.
async fn effective_ctx(engine: &Engine, m: &ModelSpec) -> Option<u64> {
    let spec = engine.cfg.read().unwrap().backends.iter().find(|b| b.id == m.backend).cloned()?;
    let http = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().ok()?;
    let base = spec.url.trim_end_matches('/').to_string();
    match spec.kind.as_str() {
        "ollama" => {
            let j: Value = http.get(format!("{base}/api/ps")).send().await.ok()?.json().await.ok()?;
            j["models"].as_array()?.iter().find(|x| x["name"] == m.model.as_str() || x["model"] == m.model.as_str() || x["name"].as_str().map(|n| n.trim_end_matches(":latest") == m.model).unwrap_or(false))?["context_length"].as_u64()
        }
        "llamacpp" | "llama-swap" => {
            let path = if spec.kind == "llama-swap" { format!("{base}/upstream/{}/props", m.model) } else { format!("{base}/props") };
            let j: Value = http.get(path).send().await.ok()?.json().await.ok()?;
            j["default_generation_settings"]["n_ctx"].as_u64().or_else(|| j["n_ctx"].as_u64())
        }
        _ => None,
    }
}

/// The longest context the model was trained for (Ollama only).
async fn trained_ctx(engine: &Engine, m: &ModelSpec) -> Option<u64> {
    let spec = engine.cfg.read().unwrap().backends.iter().find(|b| b.id == m.backend).cloned()?;
    if spec.kind != "ollama" {
        return None;
    }
    let http = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().ok()?;
    let j: Value = http.post(format!("{}/api/show", spec.url.trim_end_matches('/'))).json(&json!({"model": m.model})).send().await.ok()?.json().await.ok()?;
    j["model_info"].as_object()?.iter().find(|(k, _)| k.ends_with(".context_length")).and_then(|(_, v)| v.as_u64())
}

/// Check one model.
pub async fn check(engine: &Arc<Engine>, id: &str) -> Value {
    let Ok(m) = engine.model(id) else { return json!({"model": id, "ok": false, "problems": ["Not in the config."]}) };
    let mut problems: Vec<String> = vec![];
    let mut notes: Vec<String> = vec![];
    if let Some(k) = known_issues(&m.model) {
        problems.push(k.into());
    }
    let avail = engine.availability.read().unwrap().get(id).cloned().unwrap_or_else(|| "unknown".into());
    if avail == "offline" || avail == "missing" {
        problems.push(if avail == "offline" { format!("Backend {} isn't answering. Start it, then check again.", m.backend) } else { format!("{} isn't downloaded on {}.", m.model, m.backend) });
        return json!({"model": id, "name": m.model, "ok": false, "present": false, "problems": problems, "at": crate::now_secs()});
    }
    problems.extend(short_ctx(m.ctx));
    if let Err(e) = engine.scheduler.acquire(id, None).await {
        problems.push(format!("Couldn't load it: {e}"));
        return json!({"model": id, "name": m.model, "ok": false, "present": true, "problems": problems, "at": crate::now_secs()});
    }
    let backend = engine.scheduler.backend_for(&m);
    let mut scores = vec![];
    let mut tok_s: Option<f64> = None;
    for (i, (ask, tool, arg)) in PROBES.iter().enumerate() {
        let msgs = vec![json!({"role": "system", "content": probe_prompt()}), json!({"role": "user", "content": ask})];
        let opts = ChatOpts { max_tokens: Some(PROBE_TOKENS), temperature: Some(0.0), ..Default::default() };
        match tokio::time::timeout(Duration::from_secs(180), backend.chat(&m, &msgs, opts)).await {
            Ok(Ok(r)) => {
                scores.push(score_reply(&without_thinking(&r.text), tool, arg));
                // The first call may include loading; time the second.
                if i == 1 && r.seconds > 0.0 && r.tokens > 3 {
                    tok_s = Some((r.tokens as f64 / r.seconds * 10.0).round() / 10.0);
                }
            }
            Ok(Err(e)) => {
                problems.push(format!("A test request failed: {e}"));
                scores.push(0);
            }
            Err(_) => {
                problems.push("A test request took over 3 minutes.".into());
                scores.push(0);
            }
        }
    }
    // Native tool calling, the way agents use it now: real tool definitions in, tool calls out.
    let native = {
        let defs = crate::tools::definitions_for(&["read", "grep"]);
        let msgs = vec![json!({"role": "system", "content": "[[ocadox:doctor]] You are a coding agent. Use the tools."}), json!({"role": "user", "content": "Read the file README.md."})];
        let opts = ChatOpts { max_tokens: Some(PROBE_TOKENS), temperature: Some(0.0), tools: Some(defs), ..Default::default() };
        match tokio::time::timeout(Duration::from_secs(180), backend.chat(&m, &msgs, opts)).await {
            Ok(Ok(r)) if r.tool_calls.first().map(|c| c.name == "read" && c.args.to_string().contains("README.md")).unwrap_or(false) => "works",
            Ok(Ok(_)) => "unreliable",
            Ok(Err(e)) if e.to_string().to_lowercase().contains("tool") => "unsupported",
            _ => "unreliable",
        }
    };
    if native != "works" {
        engine.mark_no_native_tools(id);
    }
    let eff = effective_ctx(engine, &m).await;
    let trained = trained_ctx(engine, &m).await;
    engine.scheduler.release(id);
    if let Some(e) = eff {
        if e < m.ctx {
            problems.push(format!("The server runs it with {e} tokens of context, not the {} in your config, so long prompts get cut off.{}", m.ctx, ctx_fix(engine, &m)));
        }
    }
    if let Some(t) = trained {
        if m.ctx > t {
            problems.push(format!("The config asks for {} tokens but the model was trained for {t}. Set ctx to {t} or less.", m.ctx));
        }
    }
    let tool = match scores.iter().map(|s| *s as u32).sum::<u32>() {
        4 => "clean",
        0 => "broken",
        _ if scores.contains(&0) => "unreliable",
        _ => "needs repair",
    };
    // Agents use native tool calls when they work; the text test only matters
    // for models that need tools given as text.
    match if native == "works" { "clean" } else { tool } {
        "broken" => problems.push("It couldn't make a usable tool call. Use it for plain writing jobs, or switch to a model trained for tools.".into()),
        "unreliable" => problems.push("Some tool calls were unusable even after repair. Expect retries.".into()),
        "needs repair" => notes.push("Its tool calls needed Ocadox's repair layer (stray text, quotes, trailing commas). That works, but costs a little time.".into()),
        _ => {}
    }
    match (native, tool) {
        ("works", "broken" | "unreliable") => notes.push("Its tool calls as text didn't hold up, but it doesn't need them: native tool calls work.".into()),
        ("works", _) => {}
        (_, "broken") => {}
        ("unsupported", _) => notes.push("It can't take native tool calls on this server, so Ocadox gives it its tools as text, which worked in the test above.".into()),
        _ => notes.push(format!("Its native tool calls didn't come out right, so Ocadox uses text tool calls for it this session. To make that stick, set \"native_tools\": false for {id} in ocadox.config.json.")),
    }
    if let (Some(t), Some(want)) = (tok_s, m.tok_s) {
        if t < want * 0.5 {
            notes.push(format!("It ran at {t} tok/s, under half the {want} in your config. It may be spilling out of VRAM, or the GPU is capped."));
        }
    }
    json!({
        "model": id, "name": m.model, "ok": problems.is_empty(), "present": true,
        "tool_calls": tool, "native_tools": native, "scores": scores, "tok_s": tok_s,
        "ctx": {"config": m.ctx, "server": eff, "trained": trained},
        "problems": problems, "notes": notes, "at": crate::now_secs(),
    })
}

fn ctx_fix(engine: &Engine, m: &ModelSpec) -> String {
    let kind = engine.cfg.read().unwrap().backends.iter().find(|b| b.id == m.backend).map(|b| b.kind.clone()).unwrap_or_default();
    match kind.as_str() {
        "ollama" => format!(" Ocadox asks Ollama for {} on every request, so this usually means another app loaded it first; it will reload at the right size. To be safe, set OLLAMA_CONTEXT_LENGTH={} for the Ollama server (see Faster settings).", m.ctx, m.ctx),
        "llamacpp" | "llama-swap" => format!(" Start llama-server with -c {} (see Faster settings).", m.ctx),
        _ => String::new(),
    }
}

/// Check every turned-on model (or `ids`), one at a time.
pub async fn run(engine: &Arc<Engine>, ids: &[String], progress: impl Fn(&Value)) -> Result<Value> {
    let ids: Vec<String> = if ids.is_empty() { engine.cfg.read().unwrap().models.iter().filter(|m| m.enabled).map(|m| m.id.clone()).collect() } else { ids.to_vec() };
    let mut out = vec![];
    for id in &ids {
        let r = check(engine, id).await;
        progress(&r);
        out.push(r);
    }
    let report = json!({"at": crate::now_secs(), "models": out});
    let p = engine.cfg.read().unwrap().state_dir().join("doctor.json");
    // Keep earlier results for models not checked this time.
    let mut all: Vec<Value> = latest(engine)["models"].as_array().cloned().unwrap_or_default();
    all.retain(|r| !ids.iter().any(|id| r["model"] == id.as_str()));
    all.extend(report["models"].as_array().cloned().unwrap_or_default());
    let _ = std::fs::write(p, serde_json::to_string_pretty(&json!({"at": report["at"], "models": all}))?);
    // Measured speed replaces the config's guess (kept in .ocadox/scores.json).
    let measured: Vec<(String, f64)> = report["models"].as_array().into_iter().flatten().filter_map(|r| Some((r["model"].as_str()?.to_string(), r["tok_s"].as_f64()?))).collect();
    if !measured.is_empty() {
        let sp = engine.cfg.read().unwrap().state_dir().join("scores.json");
        let mut scores: Value = std::fs::read_to_string(&sp).ok().and_then(|t| serde_json::from_str(&t).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
        let mut cfg = engine.cfg.write().unwrap();
        for (id, t) in measured {
            if !scores[&id].is_object() {
                scores[&id] = json!({});
            }
            scores[&id]["tok_s"] = json!(t);
            if let Some(m) = cfg.models.iter_mut().find(|m| m.id == id) {
                m.tok_s = Some(t);
            }
        }
        drop(cfg);
        let _ = std::fs::write(&sp, serde_json::to_string_pretty(&scores)?);
    }
    // A model that now passes comes back on; one that fails goes off.
    engine.refresh_availability().await;
    Ok(report)
}

pub fn latest(engine: &Engine) -> Value {
    let cfg = engine.cfg.read().unwrap();
    let p = cfg.state_dir().join("doctor.json");
    let mut v: Value = std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    for r in v["models"].as_array_mut().into_iter().flatten() {
        if let Some(m) = cfg.models.iter().find(|m| r["model"] == m.id.as_str()) {
            refresh_ctx(r, m.ctx);
        }
        native_first(r);
    }
    v
}

/// Saved before native tool calls counted: when they work, a failed text
/// test isn't a problem (agents use native calls).
fn native_first(r: &mut Value) {
    if r["native_tools"] != "works" {
        return;
    }
    if let Some(p) = r["problems"].as_array_mut() {
        p.retain(|x| !x.as_str().is_some_and(|s| s.starts_with("It couldn't make a usable tool call") || s.starts_with("Some tool calls were unusable")));
        r["ok"] = json!(p.is_empty());
    }
}

/// A saved check whose context findings no longer match the config (it was
/// changed since): those findings are redone from the current size.
fn refresh_ctx(r: &mut Value, ctx: u64) {
    if r["ctx"]["config"].as_u64() == Some(ctx) || !r["problems"].is_array() {
        return;
    }
    let trained = r["ctx"]["trained"].as_u64();
    let p = r["problems"].as_array_mut().unwrap();
    p.retain(|x| !x.as_str().is_some_and(|s| s.starts_with("The config gives it") || s.starts_with("The server runs it with") || s.starts_with("The config asks for")));
    if let Some(s) = short_ctx(ctx) {
        p.insert(0, json!(s));
    }
    if let Some(t) = trained.filter(|t| ctx > *t) {
        p.push(json!(format!("The config asks for {ctx} tokens but the model was trained for {t}. Set ctx to {t} or less.")));
    }
    r["ok"] = json!(p.is_empty());
    r["ctx"]["config"] = json!(ctx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoring() {
        assert_eq!(score_reply(r#"{"tool": "read_file", "args": {"path": "README.md"}}"#, "read_file", "README.md"), 2);
        assert_eq!(score_reply("Sure! {'tool': 'read_file', 'args': {'path': 'README.md',},}", "read_file", "README.md"), 1);
        assert_eq!(score_reply("I would read the README.", "read_file", "README.md"), 0);
        assert_eq!(score_reply(r#"{"tool": "search", "args": {"pattern": "x"}}"#, "read_file", "README.md"), 0);
        assert!(known_issues("qwen2.5-coder:14b").is_some());
        assert!(known_issues("qwen3-coder:30b").is_none());
        // A thinking model's reasoning isn't held against its answer.
        let r = without_thinking("<think>The user wants the README, so I should call read_file.</think>{\"tool\": \"read_file\", \"args\": {\"path\": \"README.md\"}}");
        assert_eq!(score_reply(&r, "read_file", "README.md"), 2);
        assert_eq!(without_thinking("<think>still going when the tokens ran out"), "");
    }

    #[test]
    fn a_failed_text_test_isnt_a_problem_when_native_tool_calls_work() {
        // As saved by older checks (gpt-oss: native works, text test failed).
        let mut r = json!({"model": "m", "ok": false, "native_tools": "works", "ctx": {"config": 32768},
            "problems": ["It couldn't make a usable tool call. Use it for plain writing jobs, or switch to a model trained for tools."]});
        native_first(&mut r);
        assert!(r["problems"].as_array().unwrap().is_empty());
        assert_eq!(r["ok"], true);
        // Without working native calls, the failure stands.
        let mut r = json!({"native_tools": "unsupported", "problems": ["It couldn't make a usable tool call."]});
        native_first(&mut r);
        assert_eq!(r["problems"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn context_findings_follow_the_current_config() {
        let mut r = json!({"model": "m", "ok": false, "ctx": {"config": 8192, "trained": 262144},
            "problems": [short_ctx(8192).unwrap(), "Some tool calls were unusable even after repair. Expect retries."]});
        refresh_ctx(&mut r, 32_768);
        assert_eq!(r["problems"].as_array().unwrap().len(), 1);
        assert!(r["problems"][0].as_str().unwrap().starts_with("Some tool calls"));
        let mut r = json!({"model": "m", "ok": false, "ctx": {"config": 8192}, "problems": [short_ctx(8192).unwrap()]});
        refresh_ctx(&mut r, 16_384);
        assert_eq!(r["ok"], true);
    }
}
