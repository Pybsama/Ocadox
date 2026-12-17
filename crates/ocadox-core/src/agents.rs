//! Custom agents: your own agent, with its own instructions, model and tools,
//! defined in a markdown file. The same format as OpenCode's, so OpenCode
//! agent files work as they are.
//!
//! Where they're read from (yours win over the built-ins, first found wins):
//!   .ocadox/agents/<name>.md
//!   .opencode/agent/<name>.md and .opencode/agents/<name>.md
//!
//! A file:
//!   ---
//!   description: Reviews changes for bugs and missing tests
//!   mode: subagent          # primary (start tasks with it), subagent (others
//!                           # call it with the subagent tool), or all (both)
//!   model: reason           # a kind of work (code, reason, write, vision, fast, plan),
//!                           # a model id from ocadox.config.json, or a model tag
//!   tools:                  # leave out for all tools; or switch some off:
//!     write: false
//!     edit: false
//!     shell: false
//!   steps: 20               # most turns it gets
//!   ---
//!   You review code. Look for bugs, unclear names and missing tests...
//!
//! Use one: start a task with "@review ..." (or pick it in the app, or
//! `ocadox run --agent=review`), or let another agent call it with subagent.

use crate::engine::Engine;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Agent {
    pub name: String,
    pub description: String,
    /// primary, subagent or all.
    pub mode: String,
    pub model: Option<String>,
    /// Tools switched on (None: all). Canonical names, see tools.rs.
    pub tools: Option<Vec<String>>,
    /// Tools switched off.
    pub off: Vec<String>,
    pub prompt: String,
    pub temperature: Option<f64>,
    pub steps: Option<u32>,
    pub source: String,
}

impl Agent {
    pub fn primary(&self) -> bool {
        self.mode != "subagent"
    }
    pub fn subagent(&self) -> bool {
        self.mode != "primary"
    }
    /// Whether this agent may use `tool` (a canonical name). finish always.
    pub fn allows(&self, tool: &str) -> bool {
        if tool == "finish" {
            return true;
        }
        let base = tool.split('.').next().unwrap_or(tool);
        if self.off.iter().any(|t| t == tool || t == base || (t == "mcp" && tool.contains('.'))) {
            return false;
        }
        match &self.tools {
            None => true,
            Some(on) => on.iter().any(|t| t == tool || t == base),
        }
    }
    pub fn to_json(&self) -> Value {
        json!({"name": self.name, "description": self.description, "mode": self.mode, "model": self.model, "tools": self.tools, "off": self.off, "steps": self.steps, "source": self.source})
    }
}

/// Names of the built-in agents.
pub const BUILTIN_NAMES: &[&str] = &["explore", "review"];

/// Built-in agents, like OpenCode's explore: you can override them with a file of the same name.
const BUILTIN: &[(&str, &str)] = &[
    (
        "explore",
        "---\ndescription: Finds things in the codebase fast and reports where they are\nmode: subagent\nmodel: fast\ntools: read, glob, grep, lookup, find_code, docs\nsteps: 12\n---\nYou explore codebases. Find what you're asked about quickly with glob, grep and read, then answer with the exact files, functions and line numbers, and a sentence on how the pieces fit. Don't guess: if you didn't find it, say what you searched.",
    ),
    (
        "review",
        "---\ndescription: Reviews the changes in this run for bugs, edge cases and missing tests\nmode: all\nmodel: reason\ntools: read, glob, grep, lookup, find_code, docs, shell\nsteps: 20\n---\nYou review code changes. Start with `git diff` (run it with shell) to see what changed, read the surrounding code, and look for: bugs and edge cases, error handling, names that mislead, and missing or weak tests. Run the tests if there's a command for them. Don't change any files. Reply with a short list of findings, most important first, each with the file and line and a suggested fix, or say plainly that it looks right.",
    ),
];

/// Map an OpenCode tool name to Ocadox's.
fn tool_name(t: &str) -> String {
    match t.trim().to_lowercase().as_str() {
        "bash" | "run_command" => "shell".into(),
        "patch" | "multiedit" | "apply_patch" => "edit".into(),
        "list" | "list_files" => "glob".into(),
        "task" | "ask" => "subagent".into(),
        "todoread" => "todowrite".into(),
        "webfetch" | "websearch" | "codesearch" => "web".into(), // not available: Ocadox is local-only
        t => t.to_string(),
    }
}

/// Parse an agent file.
pub fn parse(name: &str, text: &str, source: &str) -> Agent {
    let mut a = Agent { name: name.to_lowercase(), description: String::new(), mode: "all".into(), model: None, tools: None, off: vec![], prompt: String::new(), temperature: None, steps: None, source: source.into() };
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let (front, body) = match text.strip_prefix("---").and_then(|r| r.split_once("\n---")) {
        Some((f, b)) => (f.to_string(), b.trim_start_matches(['-', '\r', '\n']).to_string()),
        None => (String::new(), text.to_string()),
    };
    a.prompt = body.trim().to_string();
    let mut in_tools = false;
    let mut on: Vec<String> = vec![];
    let mut any_on_list = false;
    for line in front.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        let Some((k, v)) = line.trim().split_once(':') else { continue };
        let (k, v) = (k.trim().to_lowercase(), v.split(" #").next().unwrap_or("").trim().trim_matches(['"', '\'']).to_string());
        if indented && in_tools {
            // tools:\n  write: false
            let t = tool_name(&k);
            match v.as_str() {
                "false" | "no" | "off" => a.off.push(t),
                _ => on.push(t),
            }
            continue;
        }
        in_tools = false;
        match k.as_str() {
            "description" => a.description = v,
            "mode" => a.mode = if ["primary", "subagent", "all"].contains(&v.to_lowercase().as_str()) { v.to_lowercase() } else { "all".into() },
            "model" if !v.is_empty() => a.model = Some(v),
            "temperature" => a.temperature = v.parse().ok(),
            "steps" | "maxsteps" | "max_steps" => a.steps = v.parse().ok(),
            "tools" => {
                if v.is_empty() {
                    in_tools = true;
                } else {
                    // tools: read, grep  or  tools: [read, grep]
                    any_on_list = true;
                    a.tools = Some(v.trim_matches(['[', ']']).split(',').map(tool_name).filter(|t| !t.is_empty()).collect());
                }
            }
            "prompt" if a.prompt.is_empty() => a.prompt = v,
            _ => {}
        }
    }
    // OpenCode's map lists what's switched off; "true" entries just confirm.
    if !any_on_list && !on.is_empty() && a.off.is_empty() {
        a.tools = None;
    }
    a
}

fn dirs(engine: &Engine) -> Vec<PathBuf> {
    let cfg = engine.cfg.read().unwrap();
    let ws = PathBuf::from(&cfg.workspace);
    vec![cfg.state_dir().join("agents"), ws.join(".opencode").join("agent"), ws.join(".opencode").join("agents")]
}

/// Every agent: yours first, then the built-ins you haven't replaced.
pub fn list(engine: &Engine) -> Vec<Agent> {
    let mut out: Vec<Agent> = vec![];
    for d in dirs(engine) {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut files: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
        files.sort();
        for p in files {
            let name = p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
            if name.is_empty() || out.iter().any(|a| a.name == name) {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&p) {
                out.push(parse(&name, &text, &p.to_string_lossy()));
            }
        }
    }
    // Your workers (AI coworkers) are agents too.
    for name in crate::workers::names(engine) {
        if !out.iter().any(|a| a.name == name) {
            if let Some(a) = crate::workers::as_agent(engine, &name) {
                out.push(a);
            }
        }
    }
    for (name, text) in BUILTIN {
        if !out.iter().any(|a| a.name == *name) {
            out.push(parse(name, text, "built in"));
        }
    }
    out
}

pub fn get(engine: &Engine, name: &str) -> Option<Agent> {
    let n = name.trim().trim_start_matches('@').to_lowercase();
    list(engine).into_iter().find(|a| a.name == n)
}

/// The model an agent runs on: its `model` as a kind of work, a model id, or
/// a model tag (OpenCode's "provider/model" works by its model part); else
/// the best model for `default_skill`.
pub fn model_for(engine: &Engine, a: &Agent, default_skill: &str) -> Option<String> {
    let skills = ["code", "reason", "vision", "fast", "plan"];
    if let Some(m) = &a.model {
        let m = m.trim();
        if skills.contains(&m) {
            return engine.router.route(m).ok().map(|r| r.model);
        }
        let tag = m.rsplit('/').next().unwrap_or(m);
        let cfg = engine.cfg.read().unwrap();
        if let Some(found) = cfg.models.iter().find(|x| x.id == m || x.id == tag || x.model == tag || x.model.trim_end_matches(":latest") == tag) {
            return Some(found.id.clone());
        }
    }
    engine.router.route(default_skill).ok().map(|r| r.model)
}

/// "@name rest of task": the agent and the task without the mention.
pub fn mention(engine: &Engine, task: &str) -> Option<(Agent, String)> {
    let t = task.trim_start();
    let rest = t.strip_prefix('@')?;
    let (name, task) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let a = get(engine, name)?;
    a.primary().then(|| (a, task.trim().to_string()))
}

/// Write a new agent file from the app's form.
pub fn save(engine: &Engine, name: &str, description: &str, mode: &str, model: &str, tools_off: &[String], prompt: &str) -> anyhow::Result<String> {
    let name: String = name.trim().to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    if name.trim_matches('-').is_empty() {
        anyhow::bail!("Give the agent a name.");
    }
    if prompt.trim().is_empty() {
        anyhow::bail!("Write the agent's instructions.");
    }
    let mut front = format!("---\ndescription: {}\nmode: {}\n", description.trim().replace('\n', " "), if ["primary", "subagent", "all"].contains(&mode) { mode } else { "all" });
    if !model.trim().is_empty() {
        front += &format!("model: {}\n", model.trim());
    }
    if !tools_off.is_empty() {
        front += "tools:\n";
        for t in tools_off {
            front += &format!("  {t}: false\n");
        }
    }
    let dir = engine.cfg.read().unwrap().state_dir().join("agents");
    std::fs::create_dir_all(&dir)?;
    let p = dir.join(format!("{name}.md"));
    std::fs::write(&p, format!("{front}---\n{}\n", prompt.trim()))?;
    Ok(p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_opencode_agent_files() {
        let a = parse(
            "Docs-Writer",
            "---\ndescription: Writes docs\nmode: subagent\nmodel: anthropic/qwen3:8b\ntemperature: 0.3\ntools:\n  write: true\n  bash: false\n  webfetch: false\n---\nYou write documentation.\n",
            "x",
        );
        assert_eq!(a.name, "docs-writer");
        assert_eq!(a.mode, "subagent");
        assert_eq!(a.model.as_deref(), Some("anthropic/qwen3:8b"));
        assert_eq!(a.temperature, Some(0.3));
        assert!(a.allows("write") && a.allows("read") && !a.allows("shell") && a.allows("finish"));
        assert_eq!(a.prompt, "You write documentation.");
        let b = parse("explore", BUILTIN[0].1, "built in");
        assert!(b.allows("grep") && !b.allows("edit") && !b.allows("shell"));
        assert!(!b.primary() && b.subagent());
        let c = parse("plain", "Just a prompt with no front matter.", "x");
        assert_eq!(c.mode, "all");
        assert!(c.allows("edit"));
    }
}
