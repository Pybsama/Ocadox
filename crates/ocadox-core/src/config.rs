//! ocadox.config.json. Same format as before: backends, models with skill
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
    /// Which machine this server runs on (see `machines`). Unset: this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

/// Another computer in your house whose GPU Ocadox can use.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineSpec {
    pub id: String,
    pub name: String,
    /// Memory Ocadox may fill with models there.
    pub vram_gb: f64,
    /// `ocadox node` on that machine, for live GPU stats (optional).
    pub node_url: Option<String>,
    pub token: Option<String>,
    /// How fast its GPU is next to this computer's (1.0 the same, 0.25 a
    /// quarter as fast). The brain sends work to a slower machine when this
    /// one is busy, not before. Unset means as fast.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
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
    /// Offer native tool calling (default on). Set false for models that
    /// handle the JSON-in-text format better.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_tools: Option<bool>,
    #[serde(default)]
    pub vision: bool,
    #[serde(default)]
    pub adapters: Vec<AdapterSpec>,
    /// Set false to keep a model in the config without routing to it.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// llama.cpp only: save and restore this model's prompt cache between sessions
    /// (needs llama-server started with --slot-save-path).
    #[serde(default)]
    pub slot_cache: bool,
    /// Night shift: the Hugging Face weights this model was quantized from, so
    /// Ocadox can train a LoRA adapter for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub train: Option<TrainSpec>,
    /// A night-shift model's LoRA adapter (GGUF), so brain packs can carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_file: Option<String>,
    /// llama.cpp only, for `ocadox tune`: the model's GGUF file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gguf: Option<String>,
    /// llama.cpp only: a small GGUF from the same family for speculative decoding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    /// Set by the night shift on models it created: the model they were trained from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trained_from: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrainSpec {
    /// e.g. "Qwen/Qwen3.5-9B"
    pub hf_base: String,
    /// Which kinds of steps to learn from. Defaults to the model's best skill.
    #[serde(default)]
    pub skills: Vec<String>,
}

fn yes() -> bool {
    true
}

/// Agents need room: the tool list, instructions and a few files overflow 8K,
/// and Ollama silently drops the start of the conversation when they do.
fn default_ctx() -> u64 {
    32_768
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
    /// none | bwrap (Linux) | seatbelt (macOS) | docker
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
    /// Commands that must pass before a task counts as done.
    pub commands: Vec<String>,
    pub max_retries: u32,
    /// With no commands set, use the project's own tests (cargo test, npm test,
    /// pytest, go test...), found from its files.
    pub detect: bool,
}

impl Default for CheckerSpec {
    fn default() -> Self {
        Self { commands: vec![], max_retries: 2, detect: true }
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
    /// Click-through flows to check after UI steps, each screenshotted:
    /// [{"name": "sign up", "steps": [{"click": "#signup"}, {"type": ["#email", "a@b.c"]}, {"press": "Enter"}, {"shot": "after submit"}]}]
    pub flows: Vec<FlowSpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FlowSpec {
    pub name: String,
    pub steps: Vec<serde_json::Value>,
}

impl Default for LookSpec {
    fn default() -> Self {
        Self { enabled: true, browser: None, url: None, max_rounds: 2, width: 1280, height: 800, mobile: false, flows: vec![] }
    }
}

/// The electricity receipt.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EnergySpec {
    /// What you pay per kWh.
    pub price_per_kwh: f64,
    pub currency: String,
    /// A cloud API price to compare against, per million tokens. Set these to
    /// the API you'd otherwise use; the defaults are only a reference point.
    pub cloud_input_per_mtok: f64,
    pub cloud_output_per_mtok: f64,
}

impl Default for EnergySpec {
    fn default() -> Self {
        Self { price_per_kwh: 0.15, currency: "$".into(), cloud_input_per_mtok: 3.0, cloud_output_per_mtok: 15.0 }
    }
}

/// Tournament mode: several models attempt the same step; checks or a judge pick the winner.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TournamentSpec {
    pub enabled: bool,
    /// How many models compete.
    pub size: usize,
    /// Which kinds of steps get a tournament.
    pub kinds: Vec<String>,
    /// Only hold tournaments for fix steps (after a check failed).
    pub only_fixes: bool,
    /// For UI steps, screenshot every entrant and pick the best-looking page.
    pub visual: bool,
    /// Who picks between pages in a visual tournament: "auto" (the vision model) or "you".
    pub pick: String,
    /// When you pick: how long to wait before the vision model's choice is used.
    pub pick_wait_secs: u64,
}

impl Default for TournamentSpec {
    fn default() -> Self {
        Self { enabled: false, size: 3, kinds: vec!["code".into()], only_fixes: false, visual: true, pick: "auto".into(), pick_wait_secs: 900 }
    }
}

/// Inline code completion for editors (the VS Code extension).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AutocompleteSpec {
    pub enabled: bool,
    /// Which model completes. Unset: an already-loaded fast or code model.
    pub model: Option<String>,
    pub max_tokens: u32,
}

impl Default for AutocompleteSpec {
    fn default() -> Self {
        Self { enabled: true, model: None, max_tokens: 64 }
    }
}

/// Code search by meaning.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchSpec {
    /// A local embedding model (e.g. "nomic-embed-text" on Ollama). Without one, search uses keywords only.
    pub embed_model: Option<String>,
    /// Which backend serves it. Defaults to the first non-demo backend.
    pub embed_backend: Option<String>,
    /// Most chunks to embed per search (the rest use keywords).
    pub max_chunks: usize,
}

impl Default for SearchSpec {
    fn default() -> Self {
        Self { embed_model: None, embed_backend: None, max_chunks: 4000 }
    }
}

/// Your commands, run at fixed points. {file} and {files} are filled in.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HooksSpec {
    /// After a model writes or edits a file, e.g. "npx prettier --write {file}".
    pub after_edit: Vec<String>,
    /// After each finished step, e.g. "cargo fmt".
    pub after_step: Vec<String>,
    /// Before any command a model runs. A non-zero exit blocks the command;
    /// the command is in $OCADOX_COMMAND.
    pub before_command: Vec<String>,
    /// After a run finishes. $OCADOX_RUN_STATE is done, failed or stopped.
    pub after_run: Vec<String>,
}

/// A task that runs by itself at a set time.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduleSpec {
    pub name: String,
    pub task: String,
    /// Local time, "HH:MM".
    pub at: String,
    /// mon..sun; empty means every day.
    pub days: Vec<String>,
    pub enabled: bool,
    /// "build" or "ask".
    pub mode: String,
}

impl Default for ScheduleSpec {
    fn default() -> Self {
        Self { name: String::new(), task: String::new(), at: "03:00".into(), days: vec![], enabled: true, mode: "build".into() }
    }
}

/// Stops runs that go off the rails.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BudgetSpec {
    pub max_minutes: Option<f64>,
    pub max_tokens: Option<u64>,
    pub max_kwh: Option<f64>,
    /// The same tool call this many times in a row means the model is stuck.
    pub repeat_limit: u32,
    /// This many turns in a row without a file change or a new finding is a stall.
    pub stall_turns: u32,
}

impl Default for BudgetSpec {
    fn default() -> Self {
        Self { max_minutes: Some(60.0), max_tokens: Some(3_000_000), max_kwh: None, repeat_limit: 3, stall_turns: 10 }
    }
}

/// Quick error checks after every edit, fed straight back to the model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagnosticsSpec {
    pub enabled: bool,
    /// Per file extension, overriding the built-in checks. {file} is filled in; "" turns one off.
    pub commands: BTreeMap<String, String>,
    /// Also run project-wide type checks (cargo check, tsc --noEmit) when the project has them.
    pub project: bool,
    pub timeout_secs: u64,
}

impl Default for DiagnosticsSpec {
    fn default() -> Self {
        Self { enabled: true, commands: BTreeMap::new(), project: true, timeout_secs: 120 }
    }
}

/// Doubt highlighting: mark written lines the model was unsure about.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DoubtSpec {
    pub enabled: bool,
    /// A line is flagged when its least likely token is below this probability.
    pub threshold: f64,
}

impl Default for DoubtSpec {
    fn default() -> Self {
        Self { enabled: true, threshold: 0.35 }
    }
}

/// When a model fails a step, hand the step to another, usually bigger, one.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EscalateSpec {
    pub enabled: bool,
    /// Turns one model gets on a step before it's handed on, while there's
    /// another model to hand it to. A model left alone keeps the full max_turns.
    pub turns: u32,
    /// How many times one step may be handed on.
    pub max: u32,
    /// Hand on to the biggest model that fits (bigger models usually reason
    /// better) rather than the next best score.
    pub prefer_bigger: bool,
    /// Undo a fix attempt that left things worse than it found them (the
    /// build broke where before only tests failed).
    pub revert_worse: bool,
    /// Show the fixer fixes that worked for failures like this one before.
    pub past_fixes: bool,
}

impl Default for EscalateSpec {
    fn default() -> Self {
        Self { enabled: true, turns: 16, max: 2, prefer_bigger: true, revert_worse: true, past_fixes: true }
    }
}

/// A second opinion on the finished change, from a different model than the one that wrote it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewSpec {
    /// Review the change before a build run counts as done.
    pub enabled: bool,
    /// Rounds of "fix what the reviewer found" before the change is kept as it is.
    pub rounds: u32,
}

impl Default for ReviewSpec {
    fn default() -> Self {
        Self { enabled: false, rounds: 1 }
    }
}

/// Night shift: overnight LoRA training gated by your own benchmark.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NightSpec {
    pub enabled: bool,
    /// Local time window, 24-hour "HH:MM".
    pub start: String,
    pub end: String,
    /// Don't train until there are at least this many verified examples for a skill.
    pub min_examples: usize,
    /// Runs the trainer. {base} {data} {out} {skill} are filled in.
    pub train_command: String,
    /// Turns the adapter into something the backend can load. {adapter} {out} {base}.
    pub convert_command: String,
    /// How many past tasks the benchmark gate replays.
    pub bench_tasks: usize,
}

impl Default for NightSpec {
    fn default() -> Self {
        Self {
            enabled: false,
            start: "01:00".into(),
            end: "06:00".into(),
            min_examples: 20,
            train_command: "python scripts/train_lora.py --base {base} --data {data} --out {out}".into(),
            convert_command: "python scripts/convert_lora.py --adapter {adapter} --base {base} --out {out}".into(),
            bench_tasks: 8,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerSpec {
    pub name: String,
    /// A program to start (stdio). Leave empty for a hosted server (url).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// A hosted server's address (Streamable HTTP). Its data goes online;
    /// your models stay local. Offline mode turns it off.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Headers for a hosted server, like Authorization; "secret:NAME" values
    /// come from ~/.ocadox/secrets.json.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Offer its tools only when a task is about it (any of these words, or
    /// "#name"). Empty: always.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<String>,
    /// At most this many of its tools per task, the ones that fit best (0: all).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_tools: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub workspace: String,
    pub backends: Vec<BackendSpec>,
    pub models: Vec<ModelSpec>,
    pub pins: BTreeMap<String, String>,
    pub rules: BTreeMap<String, String>,
    /// learned (default: estimates corrected by real results) | scores (estimates only) | rules
    pub routing: String,
    pub governor: GovernorLimits,
    pub sandbox: SandboxSpec,
    pub checker: CheckerSpec,
    pub look: LookSpec,
    /// Making images and video locally (see media.rs).
    pub media: crate::media::MediaSpec,
    /// Your own art engine (Kenneth York's Art), for paintings with no AI.
    pub art: crate::art::ArtSpec,
    /// Voices, music and sound effects made locally (see audio.rs).
    pub audio: crate::audio::AudioSpec,
    /// Where your workers (AI coworkers) live; empty: ~/.ocadox/workers.
    pub workers_dir: String,
    /// Where to find MCP servers to install (the official MCP Registry).
    pub mcp_registry: String,
    /// The desktop app's chat bubble in the corner of the screen.
    pub corner_chat: bool,
    /// Reading and searching the web (see web.rs).
    pub web: crate::web::WebSpec,
    /// Messaging your workers from your phone (see messages.rs).
    pub messages: crate::messages::MessagesSpec,
    pub energy: EnergySpec,
    pub tournament: TournamentSpec,
    pub doubt: DoubtSpec,
    pub night: NightSpec,
    /// Handing a failed step to another model (see orchestrator.rs).
    pub escalate: EscalateSpec,
    /// A different model reviews the finished change.
    pub review: ReviewSpec,
    /// Agent mode: before the agent starts, the planning model writes a short
    /// brief (where to look, what to change, how to tell it's done).
    pub agent_brief: bool,
    pub search: SearchSpec,
    pub autocomplete: AutocompleteSpec,
    pub hooks: HooksSpec,
    pub schedules: Vec<ScheduleSpec>,
    pub budget: BudgetSpec,
    pub diagnostics: DiagnosticsSpec,
    /// How many runs may work at once (each in its own worktree). More than
    /// one only helps when their models fit in VRAM together.
    pub parallel_runs: usize,
    /// Steps of one run that may work at once (independent steps on
    /// different models that fit together). Also needs governor.max_concurrency of 2 or more.
    pub parallel_steps: usize,
    /// Nothing leaves your network: see net.rs.
    pub offline: bool,
    /// Other computers whose GPUs Ocadox can use. Backends name theirs with `machine`.
    pub machines: Vec<MachineSpec>,
    /// Run models on this computer too. Off, only your other machines run
    /// models (a rented GPU, say), and this computer's GPU stays free.
    pub local_gpu: bool,
    /// Run models on your other machines (VPS, rented GPU). Off, they're
    /// kept but only this computer runs models.
    pub remote_gpus: bool,
    /// Where `ocadox bench share --send` posts results: a board you or a
    /// friend host with `ocadox board-server`. Empty: nothing is sent.
    pub leaderboard_url: String,
    /// How build tasks run: "agent" (one agent works in a loop, running the
    /// tests and calling your other models as helpers) or "steps" (the brain
    /// plans steps first and routes each to a model).
    pub default_style: String,
    /// Best-of-N: how many times agent mode attempts a whole task (different
    /// models, in separate copies); your checks pick the result. 1 = once.
    /// The default is only used when the run has checks; with stop-on-pass, a
    /// second attempt only happens when the first fails them.
    pub attempts: u32,
    /// With several attempts: stop at the first one that passes the checks.
    pub attempts_stop_on_pass: bool,
    /// Only use models that can make tool calls: agents work through tools, so
    /// one that can't fails every task. Models found unable are switched off.
    pub require_tools: bool,
    /// Quiet mode for every task: no questions (commands that need approval
    /// are skipped and listed at the end), only the result shown, no popups.
    pub quiet: bool,
    /// Folders tasks may change by default (project-relative); empty: the
    /// whole project. A task can set its own. Reading is never limited.
    pub scope: Vec<String>,
    pub mcp: Vec<McpServerSpec>,
    pub max_turns: u32,
    pub state_dir: String,
    #[serde(skip)]
    pub path: Option<PathBuf>,
    /// Problems found while loading that didn't stop it (a model whose
    /// backend is missing is turned off instead of refusing the whole file).
    #[serde(skip)]
    pub warnings: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            workspace: ".".into(),
            backends: vec![],
            models: vec![],
            pins: BTreeMap::new(),
            rules: BTreeMap::new(),
            routing: "learned".into(),
            governor: GovernorLimits::default(),
            sandbox: SandboxSpec::default(),
            checker: CheckerSpec::default(),
            look: LookSpec::default(),
            media: Default::default(),
            audio: Default::default(),
            workers_dir: String::new(),
            mcp_registry: "https://registry.modelcontextprotocol.io".into(),
            corner_chat: true,
            web: Default::default(),
            messages: Default::default(),
            art: Default::default(),
            energy: EnergySpec::default(),
            tournament: TournamentSpec::default(),
            search: SearchSpec::default(),
            autocomplete: AutocompleteSpec::default(),
            hooks: HooksSpec::default(),
            schedules: vec![],
            budget: BudgetSpec::default(),
            diagnostics: DiagnosticsSpec::default(),
            parallel_runs: 1,
            parallel_steps: 2,
            offline: false,
            machines: vec![],
            local_gpu: true,
            remote_gpus: true,
            leaderboard_url: String::new(),
            default_style: "agent".into(),
            attempts: 2,
            attempts_stop_on_pass: true,
            doubt: DoubtSpec::default(),
            night: NightSpec::default(),
            escalate: EscalateSpec::default(),
            review: ReviewSpec::default(),
            agent_brief: false,
            require_tools: true,
            quiet: false,
            scope: vec![],
            mcp: vec![],
            max_turns: 16,
            state_dir: ".ocadox".into(),
            path: None,
            warnings: vec![],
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
    /// Explicit path, ./ocadox.config.json, or ~/.config/ocadox/config.json.
    pub fn find(explicit: Option<&str>) -> Option<PathBuf> {
        let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
        let xdg = std::env::var("XDG_CONFIG_HOME").or_else(|_| std::env::var("APPDATA")).unwrap_or_else(|_| format!("{home}/.config"));
        crate::oldname::move_project(&std::env::current_dir().unwrap_or_default());
        let mut c: Vec<PathBuf> = vec![];
        if let Some(e) = explicit {
            c.push(e.into());
        }
        c.push("ocadox.config.json".into());
        c.push(format!("{xdg}/ocadox/config.json").into());
        c.into_iter().find(|p| p.is_file())
    }

    pub fn from_json(raw: serde_json::Value, path: Option<PathBuf>, workspace: Option<&str>) -> Result<Self> {
        let mut cfg: Config = serde_json::from_value(raw).context("ocadox.config.json has a field of the wrong type")?;
        let base = path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let ws = workspace.map(String::from).unwrap_or_else(|| cfg.workspace.clone());
        let ws_path = if Path::new(&ws).is_absolute() { PathBuf::from(&ws) } else { base.join(&ws) };
        crate::oldname::move_project(&ws_path);
        cfg.workspace = plain_path(ws_path.canonicalize().unwrap_or(ws_path));
        cfg.path = path;
        cfg.merge_scores();
        cfg.upgrade_old_contexts();
        cfg.add_new_skills();
        cfg.warn_orphans();
        cfg.validate()?;
        Ok(cfg)
    }

    /// Earlier setups gave the best coding models 8-16K of context, too little
    /// for agent work. A model still at one of those preset sizes gets the
    /// preset's 32K if it fits the memory budget: checked again once its exact
    /// layout is known from Ollama. Sizes you chose stay.
    /// Kinds of work added to the preset after you set up (like write) reach
    /// your models too: a preset model gets the preset's score for any kind it
    /// has none for. Scores it already has stay as they are.
    fn add_new_skills(&mut self) {
        let preset: serde_json::Value = serde_json::from_str(crate::setup::PRESET).unwrap_or_default();
        for m in &mut self.models {
            let Some(p) = preset["models"].as_array().into_iter().flatten().find(|p| p["id"] == m.id.as_str() && p["model"] == m.model.as_str()) else { continue };
            for (k, v) in p["skills"].as_object().into_iter().flatten() {
                if let (false, Some(v)) = (m.skills.contains_key(k), v.as_f64()) {
                    m.skills.insert(k.clone(), v);
                }
            }
        }
    }

    pub(crate) fn upgrade_old_contexts(&mut self) {
        // Sizes earlier presets (and setup, shrinking to fit) gave these models.
        // (Setup shortens a preset model to the longest context that fits, in 4K steps.)
        const SHORT: &[u64] = &[8192, 12_288, 16_384, 20_480, 24_576, 28_672];
        const OLD: [(&str, &[u64]); 3] = [("qwen3-coder-30b", SHORT), ("qwen3.6-27b-coding", SHORT), ("glm-4.7-flash", SHORT)];
        let preset: serde_json::Value = serde_json::from_str(crate::setup::PRESET).unwrap_or_default();
        let budget = self.governor.vram_budget_gb;
        for m in &mut self.models {
            let Some(&(_, olds)) = OLD.iter().find(|(id, _)| *id == m.id) else { continue };
            let Some(p) = preset["models"].as_array().into_iter().flatten().find(|p| p["id"] == m.id.as_str() && p["model"] == m.model.as_str()) else { continue };
            if !olds.contains(&m.ctx) {
                continue;
            }
            let old = m.ctx;
            let mut up = m.clone();
            up.ctx = p["ctx"].as_u64().unwrap_or(old);
            up.layers = up.layers.or(p["layers"].as_u64());
            up.kv_heads = up.kv_heads.or(p["kv_heads"].as_u64());
            up.head_dim = up.head_dim.or(p["head_dim"].as_u64());
            // The preset's size if it fits, else the largest that does, in 4K steps.
            if crate::hw::vram::estimate(&up, None).total > budget {
                up.ctx = (crate::hw::vram::max_context(&up, budget) / 4096 * 4096).min(up.ctx);
            }
            if up.ctx > old {
                *m = up;
            }
        }
    }

    /// No config yet: an empty one for `workspace`, to be written by the setup wizard.
    pub fn fresh(workspace: &str) -> Self {
        let ws = PathBuf::from(workspace);
        crate::oldname::move_project(&ws);
        let ws = plain_path(ws.canonicalize().unwrap_or(ws));
        let path = Path::new(&ws).join("ocadox.config.json");
        Self { workspace: ws, path: Some(path), ..Default::default() }
    }

    pub fn load(path: &Path, workspace: Option<&str>) -> Result<Self> {
        // A path to Lobe's old config: it may have just moved to the new name.
        let moved;
        let path = if path.file_name().is_some_and(|n| n == "lobe.config.json") {
            crate::oldname::move_project(path.parent().unwrap_or(Path::new(".")));
            moved = path.with_file_name("ocadox.config.json");
            if path.is_file() { path } else { moved.as_path() }
        } else {
            path
        };
        let text = std::fs::read_to_string(path).with_context(|| format!("couldn't read {}", path.display()))?;
        // Windows PowerShell and Notepad can start the file with a byte-order mark.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let raw: serde_json::Value = serde_json::from_str(text).with_context(|| format!("{} isn't valid JSON", path.display()))?;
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
        // A byte-order mark (Windows PowerShell, Notepad) would make every save fail.
        let Ok(mut raw) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')) else { return };
        patch(&mut raw);
        if let Ok(s) = serde_json::to_string_pretty(&raw) {
            let _ = std::fs::write(p, s + "\n");
        }
    }

    /// Scores imported from LocalBench (.ocadox/scores.json) win over the config file.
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

    /// A model whose backend isn't in the list can't run. Rather than refuse
    /// the whole config (and every other model with it), routing skips it
    /// (see `Config::runnable`) and the reason is kept in `warnings`.
    fn warn_orphans(&mut self) {
        let known: Vec<String> = self.backends.iter().map(|b| b.id.clone()).collect();
        for m in &self.models {
            if m.enabled && !known.contains(&m.backend) {
                self.warnings.push(format!(
                    "Model \"{}\" uses backend \"{}\", which isn't listed in backends, so it can't be used. Add a backend with the id \"{}\", or change the model's backend to one of: {}.",
                    m.id,
                    m.backend,
                    m.backend,
                    if known.is_empty() { "(none yet)".to_string() } else { known.join(", ") }
                ));
            }
        }
    }

    /// Whether a model's backend exists, so it can run at all.
    pub fn runnable(&self, id: &str) -> bool {
        self.model(id).map(|m| self.backends.iter().any(|b| b.id == m.backend)).unwrap_or(false)
    }

    fn validate(&self) -> Result<()> {
        // Local models only: no cloud APIs, ever.
        for b in &self.backends {
            if b.kind != "mock" && !crate::net::is_local(&crate::net::host_of(&b.url)) {
                bail!("Backend \"{}\": {}", b.id, crate::net::not_local(&b.url));
            }
        }
        let mut ids = std::collections::HashSet::new();
        for m in &self.models {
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
    #[test]
    fn old_preset_contexts_are_raised_but_your_own_are_kept() {
        let raw = serde_json::json!({
            "backends": [{"id": "ollama", "kind": "ollama", "url": "http://127.0.0.1:11434"}],
            "models": [
                {"id": "qwen3-coder-30b", "backend": "ollama", "model": "qwen3-coder:30b", "ctx": 8192, "file_gb": 19, "params_b": 30, "kv_bits": 8},
                {"id": "glm-4.7-flash", "backend": "ollama", "model": "glm-4.7-flash", "ctx": 4096, "file_gb": 19, "params_b": 30, "kv_bits": 8}
            ]
        });
        let c = super::Config::from_json(raw, None, Some(".")).unwrap();
        assert_eq!(c.models[0].ctx, 32_768);
        assert_eq!(c.models[0].layers, Some(48));
        assert_eq!(c.models[1].ctx, 4096);
    }

    #[test]
    fn new_kinds_of_work_reach_existing_setups() {
        let raw = serde_json::json!({
            "backends": [{"id": "ollama", "kind": "ollama", "url": "http://127.0.0.1:11434"}],
            "models": [{"id": "gemma4-26b", "backend": "ollama", "model": "gemma4:26b", "ctx": 16384, "skills": {"plan": 70}}]
        });
        let c = super::Config::from_json(raw, None, Some(".")).unwrap();
        assert_eq!(c.models[0].skills.get("write"), Some(&80.0));
        assert_eq!(c.models[0].skills.get("plan"), Some(&70.0), "your own score stays");
    }

    #[test]
    fn a_model_that_cant_reach_32k_gets_the_most_that_fits() {
        let raw = serde_json::json!({
            "backends": [{"id": "ollama", "kind": "ollama", "url": "http://127.0.0.1:11434"}],
            "models": [{"id": "glm-4.7-flash", "backend": "ollama", "model": "glm-4.7-flash", "ctx": 8192, "file_gb": 19, "params_b": 30, "kv_bits": 8}]
        });
        let c = super::Config::from_json(raw, None, Some(".")).unwrap();
        assert_eq!(c.models[0].ctx, 16_384);
        assert!(crate::hw::vram::estimate(&c.models[0], None).total <= c.governor.vram_budget_gb);
    }

    #[test]
    fn thirty_two_k_once_the_exact_layout_shows_it_fits() {
        let raw = serde_json::json!({
            "backends": [{"id": "ollama", "kind": "ollama", "url": "http://127.0.0.1:11434"}],
            "models": [{"id": "qwen3.6-27b-coding", "backend": "ollama", "model": "qwen3.6:27b-coding", "ctx": 16384, "file_gb": 18.5, "params_b": 27, "kv_bits": 8}]
        });
        let mut c = super::Config::from_json(raw, None, Some(".")).unwrap();
        // The rule of thumb says 32K won't fit in 22 GB: it gets the most that does.
        assert_eq!(c.models[0].ctx, 24_576);
        // Ollama reports a compact layout: now it fits, and it's raised.
        c.models[0].layers = Some(16);
        c.models[0].kv_heads = Some(4);
        c.models[0].head_dim = Some(256);
        c.upgrade_old_contexts();
        assert_eq!(c.models[0].ctx, 32_768);
    }

    #[test]
    fn a_config_saved_with_a_byte_order_mark_loads() {
        let dir = std::env::temp_dir().join(format!("ocadox-bom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("ocadox.config.json");
        std::fs::write(&p, "\u{feff}{}").unwrap();
        assert!(super::Config::load(&p, Some(dir.to_str().unwrap())).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::plain_path;
    use std::path::PathBuf;

    #[test]
    fn strips_windows_verbatim_prefix() {
        assert_eq!(plain_path(PathBuf::from(r"\\?\D:\a\Ocadox\demo")), r"D:\a\Ocadox\demo");
        assert_eq!(plain_path(PathBuf::from(r"\\?\UNC\server\share")), r"\\?\UNC\server\share");
        assert_eq!(plain_path(PathBuf::from("/home/k/proj")), "/home/k/proj");
    }
}
