//! lobe.config.json. Same format as before: backends, models with skill
//! scores and size facts, routing, governor limits, sandbox and checker.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Kinds of work a model can be good at.
///  plan   – the brain: splits a task into steps
///  code   – writes and edits code
///  reason – debugging, design, tricky logic
///  vision – reads screenshots and UI images
///  fast   – summaries, docs, context compaction
pub const SKILLS: [&str; 5] = ["plan", "code", "reason", "vision", "fast"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendSpec {
    pub id: String,
    /// ollama | llama-swap | llamacpp | openai | mock
    pub kind: String,
    pub url: String,
    #[serde(default, rename = "apiKey", skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterSpec {
    pub index: u32,
    pub name: String,
    #[serde(default)]
    pub skills: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSpec {
    pub id: String,
    pub backend: String,
    pub model: String,
    #[serde(default = "default_ctx")]
    pub ctx: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_gb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params_b: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quant_bits: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layers: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_heads: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_dim: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_bits: Option<f64>,
    #[serde(default)]
    pub skills: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tok_s: Option<f64>,
    #[serde(default)]
    pub resident: bool,
    #[serde(default)]
    pub constrained: bool,
    #[serde(default)]
    pub vision: bool,
    #[serde(default)]
    pub adapters: Vec<AdapterSpec>,
    /// Set false to keep a model in the config without routing to it.
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

fn default_ctx() -> u64 {
    8192
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GovernorLimits {
    pub vram_budget_gb: f64,
    pub gpu_power_limit_w: Option<f64>,
    pub temp_limit_c: Option<f64>,
    pub cpu_quota_pct: Option<f64>,
    pub ram_max_gb: Option<f64>,
    pub max_concurrency: usize,
    pub pause_when_running: Vec<String>,
}

impl Default for GovernorLimits {
    fn default() -> Self {
        Self {
            vram_budget_gb: 22.0,
            gpu_power_limit_w: None,
            temp_limit_c: Some(83.0),
            cpu_quota_pct: None,
            ram_max_gb: None,
            max_concurrency: 1,
            pause_when_running: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxSpec {
    /// none | bwrap | docker
    pub mode: String,
    pub docker_image: String,
    pub network: bool,
    /// ask | allowlist | auto
    pub approval: String,
    pub allowlist: Vec<String>,
    pub worktrees: bool,
}

impl Default for SandboxSpec {
    fn default() -> Self {
        Self {
            mode: "none".into(),
            docker_image: "debian:12-slim".into(),
            network: false,
            approval: "ask".into(),
            allowlist: ["ls", "cat", "git status", "git diff", "npm test", "npm run", "cargo test", "cargo check", "pytest", "go test", "composer test"]
                .map(String::from)
                .to_vec(),
            worktrees: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckerSpec {
    pub commands: Vec<String>,
    pub max_retries: u32,
}

impl Default for CheckerSpec {
    fn default() -> Self {
        Self { commands: vec![], max_retries: 2 }
    }
}

/// Visual checks: screenshot UI steps and have a vision model review them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LookSpec {
    pub enabled: bool,
    /// Path to Chrome, Chromium or Edge. Found automatically when unset.
    pub browser: Option<String>,
    /// Open this URL instead of the step's HTML file (for a dev server like http://localhost:5173).
    pub url: Option<String>,
    /// Review-and-fix rounds per UI step.
    pub max_rounds: u32,
    pub width: u32,
    pub height: u32,
    /// Also check a phone-sized screenshot.
    pub mobile: bool,
}

impl Default for LookSpec {
    fn default() -> Self {
        Self { enabled: true, browser: None, url: None, max_rounds: 2, width: 1280, height: 800, mobile: false }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerSpec {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub workspace: String,
    pub backends: Vec<BackendSpec>,
    pub models: Vec<ModelSpec>,
    pub pins: BTreeMap<String, String>,
    pub rules: BTreeMap<String, String>,
    /// rules | scores | learned
    pub routing: String,
    pub governor: GovernorLimits,
    pub sandbox: SandboxSpec,
    pub checker: CheckerSpec,
    pub look: LookSpec,
    pub mcp: Vec<McpServerSpec>,
    pub max_turns: u32,
    pub state_dir: String,
    #[serde(skip)]
    pub path: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            workspace: ".".into(),
            backends: vec![],
            models: vec![],
            pins: BTreeMap::new(),
            rules: BTreeMap::new(),
            routing: "scores".into(),
            governor: GovernorLimits::default(),
            sandbox: SandboxSpec::default(),
            checker: CheckerSpec::default(),
            look: LookSpec::default(),
            mcp: vec![],
            max_turns: 16,
            state_dir: ".lobe".into(),
            path: None,
        }
    }
}

/// A full path as a plain string. On Windows, canonicalize() adds a `\\?\`
/// prefix that git and many tools reject, so it's removed.
pub fn plain_path(p: PathBuf) -> String {
    let s = p.to_string_lossy().into_owned();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
        _ => s,
    }
}

impl Config {
    /// Explicit path, ./lobe.config.json, or ~/.config/lobe/config.json.
    pub fn find(explicit: Option<&str>) -> Option<PathBuf> {
        let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
        let xdg = std::env::var("XDG_CONFIG_HOME").or_else(|_| std::env::var("APPDATA")).unwrap_or_else(|_| format!("{home}/.config"));
        let mut c: Vec<PathBuf> = vec![];
        if let Some(e) = explicit {
            c.push(e.into());
        }
        c.push("lobe.config.json".into());
        c.push(format!("{xdg}/lobe/config.json").into());
        c.into_iter().find(|p| p.is_file())
    }

    pub fn from_json(raw: serde_json::Value, path: Option<PathBuf>, workspace: Option<&str>) -> Result<Self> {
        let mut cfg: Config = serde_json::from_value(raw).context("lobe.config.json has a field of the wrong type")?;
        let base = path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let ws = workspace.map(String::from).unwrap_or_else(|| cfg.workspace.clone());
        let ws_path = if Path::new(&ws).is_absolute() { PathBuf::from(&ws) } else { base.join(&ws) };
        cfg.workspace = plain_path(ws_path.canonicalize().unwrap_or(ws_path));
        cfg.path = path;
        cfg.merge_scores();
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: &Path, workspace: Option<&str>) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("couldn't read {}", path.display()))?;
        let raw: serde_json::Value = serde_json::from_str(&text).with_context(|| format!("{} isn't valid JSON", path.display()))?;
        Self::from_json(raw, Some(path.to_path_buf()), workspace)
    }

    pub fn state_dir(&self) -> PathBuf {
        let d = Path::new(&self.workspace).join(&self.state_dir);
        let _ = std::fs::create_dir_all(&d);
        d
    }

    pub fn model(&self, id: &str) -> Result<&ModelSpec> {
        self.models.iter().find(|m| m.id == id).ok_or_else(|| anyhow!("Unknown model \"{id}\""))
    }

    /// Write a change back to the config file (pins, routing, limits).
    pub fn persist(&self, patch: impl FnOnce(&mut serde_json::Value)) {
        let Some(p) = &self.path else { return };
        let Ok(text) = std::fs::read_to_string(p) else { return };
        let Ok(mut raw) = serde_json::from_str::<serde_json::Value>(&text) else { return };
        patch(&mut raw);
        if let Ok(s) = serde_json::to_string_pretty(&raw) {
            let _ = std::fs::write(p, s + "\n");
        }
    }

    /// Scores imported from LocalBench (.lobe/scores.json) win over the config file.
    fn merge_scores(&mut self) {
        let p = Path::new(&self.workspace).join(&self.state_dir).join("scores.json");
        let Ok(text) = std::fs::read_to_string(p) else { return };
        let Ok(scores) = serde_json::from_str::<serde_json::Value>(&text) else { return };
        for m in &mut self.models {
            let s = scores.get(&m.id).or_else(|| scores.get(&m.model));
            let Some(s) = s else { continue };
            if let Some(sk) = s.get("skills").and_then(|v| v.as_object()) {
                for (k, v) in sk {
                    if let Some(f) = v.as_f64() {
                        m.skills.insert(k.clone(), f);
                    }
                }
            }
            if let Some(t) = s.get("tok_s").and_then(|v| v.as_f64()) {
                m.tok_s = Some(t);
            }
        }
    }

    fn validate(&self) -> Result<()> {
        let mut ids = std::collections::HashSet::new();
        for m in &self.models {
            if !self.backends.iter().any(|b| b.id == m.backend) {
                bail!("Model \"{}\" uses backend \"{}\", which isn't listed in backends.", m.id, m.backend);
            }
            if !ids.insert(m.id.clone()) {
                bail!("Two models share the id \"{}\".", m.id);
            }
        }
        for (skill, id) in self.pins.iter().chain(self.rules.iter()) {
            if !ids.contains(id) {
                bail!("\"{skill}\" points at model \"{id}\", which isn't listed in models.");
            }
        }
        if !["rules", "scores", "learned"].contains(&self.routing.as_str()) {
            bail!("routing must be rules, scores or learned.");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::plain_path;
    use std::path::PathBuf;

    #[test]
    fn strips_windows_verbatim_prefix() {
        assert_eq!(plain_path(PathBuf::from(r"\\?\D:\a\Lobe\demo")), r"D:\a\Lobe\demo");
        assert_eq!(plain_path(PathBuf::from(r"\\?\UNC\server\share")), r"\\?\UNC\server\share");
        assert_eq!(plain_path(PathBuf::from("/home/k/proj")), "/home/k/proj");
    }
}
