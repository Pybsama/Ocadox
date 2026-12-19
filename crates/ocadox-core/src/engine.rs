//! Wires everything together and exposes the API that the desktop window,
//! the browser UI and the CLI all use: [`Engine::call`] takes a method name and
//! JSON arguments and returns JSON, so it crosses into JavaScript as-is.

use crate::backends::{Backend, ChatOpts, ChatResult};
use crate::config::{Config, ModelSpec, SKILLS};
use crate::events::Bus;
use crate::history::History;
use crate::ledger::Ledger;
use crate::hw::{vram, Governor, Monitor};
use crate::mcp::McpClient;
use crate::router::Router;
use crate::run::Run;
use crate::sandbox::{Approvals, Sandbox};
use crate::scheduler::Scheduler;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};

pub type SharedCfg = Arc<RwLock<Config>>;
/// Model id -> "ready" | "missing" | "offline" | "disabled". No entry means not checked yet.
pub type Availability = Arc<RwLock<HashMap<String, String>>>;

/// Names of API methods the UI may call.
pub const API: &[&str] = &[
    "copyInfo", "copyMake", "copyBack", "copyUpdate", "artStatus", "setArtApp", "runInfo", "mcpSearch", "mcpInstall", "connectionUrl", "connectionLogin", "connections", "connectionAdd", "connectionRemove", "messagesStatus", "messagesToken", "messagesPair", "webRead", "deskList", "workers", "workerNew", "workerAsk", "workerTeach", "workerMemory", "workerForget", "workerRoutine", "workerRemove", "workerLog", "keepPlan", "keepModels", "audioStatus", "audioSetup", "setMusicUrl", "mediaStatus", "mediaSetup", "mediaQuality", "folders", "state", "startRun", "stopRun", "approve", "setGovernor", "pin", "setRouting", "preview", "diff", "undo", "redo", "merge", "discard", "loadModel", "unloadModel", "recheck", "setEnabled",
    "benchMine", "benchLatest", "benchApply", "setTournament", "nightStatus", "nightNow", "setNight",
    "design", "setDesign", "addDesignImage", "removeDesignImage", "pickEntrant",
    "lessons", "addLesson", "removeLesson", "approvePlan", "replan", "say", "followUp", "instructions", "indexStatus", "findCode", "commands", "schedules", "saveSchedules", "runSchedule", "setParallel", "doctor", "doctorLatest", "tune", "hunks", "mergeHunks", "complete", "github", "fromIssue", "openPr", "reviewPr", "postReview", "setupScan", "setupApply", "folderBrowse", "recentFolders", "pullModels", "network", "setOffline", "setLocalGpu", "setModelsRunOn", "setMachineSpeed", "docsStatus", "docsSearch", "phone", "machines", "addMachine", "removeMachine", "packExport", "packPreview", "packImport", "packUpload", "benchShare", "benchSend", "compareLatest", "acceptHunks", "commitMessage", "commit", "termStart", "termInput", "termStop", "termOpen", "termWrite", "termResize", "termClose", "termList", "powerCapStatus", "allowPowerCap", "threads", "thread", "runFile", "threadSend", "threadRename", "threadDelete", "vpsList", "vpsConnect", "vpsKey", "vpsAdd", "vpsRemove", "vpsCheck", "vpsSetup", "vpsStatus", "vpsModel", "vpsService", "vpsLogs", "vpsPush", "vpsPull", "agents", "saveAgent", "skills", "saveSkill", "benchmarkStatus", "benchmarkStart", "benchmarkStop",
];

/// How to start a run.
#[derive(Default, Clone)]
pub struct RunOpts {
    /// Start from this commit instead of HEAD.
    pub base: Option<String>,
    /// A benchmark replay: unattended, not logged.
    pub replay: bool,
    pub pins: BTreeMap<String, String>,
    pub checks: Option<Vec<String>>,
    /// "build" (default) or "ask".
    pub mode: Option<String>,
    /// Stop after planning for you to approve or edit the plan.
    pub review: bool,
    /// Diff and merge against this commit (follow-ups).
    pub keep_base: Option<String>,
    /// Nobody is watching (scheduled tasks).
    pub unattended: bool,
    pub source: Option<String>,
    /// Images you pasted or dropped into the task: (file name, bytes).
    pub images: Vec<(String, Vec<u8>)>,
    /// "agent" or "steps"; None uses the config's default_style.
    pub style: Option<String>,
    /// A custom agent by name (or start the task with "@name").
    pub agent: Option<String>,
    /// Best-of-N attempts at the whole task; None uses the config's `attempts`.
    pub attempts: Option<u32>,
    /// Folders the task may change; None uses the config's `scope`.
    pub scope: Option<Vec<String>>,
    /// Quiet mode; None uses the config's `quiet`.
    pub quiet: Option<bool>,
}

impl RunOpts {
    /// Options from the app: {"mode": "ask", "review": true}.
    pub fn from_json(v: &Value) -> Self {
        let images = v["images"]
            .as_array()
            .into_iter()
            .flatten()
            .take(4)
            .filter_map(|i| {
                let data = i["data"].as_str()?;
                let b64 = data.split_once(',').map(|x| x.1).unwrap_or(data);
                let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.trim()).ok()?;
                (bytes.len() <= 8_000_000).then(|| (i["name"].as_str().unwrap_or("image.png").to_string(), bytes))
            })
            .collect();
        Self { mode: v["mode"].as_str().map(String::from), review: v["review"].as_bool().unwrap_or(false), images, style: v["style"].as_str().map(String::from), agent: v["agent"].as_str().filter(|a| !a.is_empty()).map(String::from), attempts: v["attempts"].as_u64().map(|n| n as u32), scope: scope_arg(&v["scope"]), quiet: v["quiet"].as_bool(), ..Default::default() }
    }
}

/// Does `available` (names a backend reports) include `name`? Ollama lists
/// untagged models as "name:latest".
pub fn has_model(available: &[String], name: &str) -> bool {
    available.iter().any(|a| a == "*" || a == name || (!name.contains(':') && *a == format!("{name}:latest")) || a.strip_suffix(":latest") == Some(name))
}

pub struct Engine {
    pub cfg: SharedCfg,
    pub bus: Bus,
    pub demo: bool,
    pub monitor: Arc<Monitor>,
    /// Models whose server said they can't take native tool calls; they get text mode.
    pub no_native_tools: Mutex<std::collections::HashSet<String>>,
    /// Share of each loaded model that Ollama runs on the CPU (it didn't all
    /// fit in the GPU), which makes it several times slower. Only spilled ones.
    pub on_cpu: RwLock<HashMap<String, f64>>,
    pub governor: Arc<Governor>,
    pub scheduler: Arc<Scheduler>,
    pub router: Router,
    pub history: Arc<History>,
    pub approvals: Arc<Approvals>,
    pub availability: Availability,
    pub ledger: Ledger,
    pub calibration: crate::doubt::Calibration,
    /// Prompt caches saved on llama.cpp servers (file names), so they can be restored.
    pub slots: Mutex<std::collections::HashSet<String>>,
    /// A long background job (benchmark or night shift), if one is running.
    pub job: Mutex<Option<String>>,
    /// Serializes the "is there room for another run?" check.
    pub admission: Mutex<()>,
    /// Latest stats from other machines' `ocadox node`.
    pub machine_stats: Mutex<HashMap<String, Value>>,
    /// Phone access, when it's on: (address to open, stop handle).
    pub phone: Mutex<Option<(String, tokio::task::AbortHandle)>>,
    /// Servers being set up right now (vps.rs).
    pub vps_jobs: Mutex<std::collections::HashSet<String>>,
    /// Offline mode, shared with the backends.
    pub offline: crate::net::Switch,
    pub runs: Mutex<Vec<Arc<Run>>>,
    pub(crate) mcp: Mutex<Vec<Arc<McpClient>>>,
}

impl Engine {
    pub fn new(cfg: Config, demo: bool) -> Arc<Self> {
        let bus = Bus::new();
        let offline: crate::net::Switch = Arc::new(std::sync::atomic::AtomicBool::new(cfg.offline));
        let backends: HashMap<String, Arc<Backend>> = cfg.backends.iter().map(|b| (b.id.clone(), Arc::new(Backend::new(b, offline.clone())))).collect();
        let monitor = Arc::new(Monitor::new(cfg.governor.pause_when_running.clone(), demo));
        let governor = Arc::new(Governor::new(cfg.governor.clone(), monitor.clone(), bus.clone()));
        let history = Arc::new(History::new(cfg.state_dir()));
        let ledger = Ledger::new(&cfg.state_dir());
        let calibration = crate::doubt::Calibration::new(&cfg.state_dir());
        let cfg: SharedCfg = Arc::new(RwLock::new(cfg));
        let scheduler = Arc::new(Scheduler::new(cfg.clone(), backends, governor.clone(), bus.clone()));
        let availability: Availability = Arc::new(RwLock::new(HashMap::new()));
        let cfg_for_slots = cfg.read().unwrap().state_dir();
        let router = Router::new(cfg.clone(), scheduler.clone(), history.clone(), availability.clone());
        Arc::new(Self {
            availability,
            ledger,
            calibration,
            job: Mutex::new(None),
            admission: Mutex::new(()),
            phone: Mutex::new(None),
            vps_jobs: Mutex::new(Default::default()),
            machine_stats: Mutex::new(HashMap::new()),
            offline,
            slots: Mutex::new(std::fs::read_to_string(cfg_state_dir_slots(&cfg_for_slots)).ok().map(|t| t.lines().map(String::from).collect()).unwrap_or_default()),
            approvals: Arc::new(Approvals::new(bus.clone())),
            cfg,
            bus,
            demo,
            monitor,
            no_native_tools: Mutex::new(Default::default()),
            on_cpu: RwLock::new(HashMap::new()),
            governor,
            scheduler,
            router,
            history,
            runs: Mutex::new(vec![]),
            mcp: Mutex::new(vec![]),
        })
    }

    /// Start background work: hardware monitor, governor, resident models, MCP servers.
    pub fn start(self: &Arc<Self>) {
        crate::runstore::restore(self);
        self.monitor.start(self.bus.clone());
        self.governor.start();
        crate::nightshift::schedule(self.clone());
        crate::schedules::run(self.clone());
        crate::cluster::watch(self.clone());
        // Attribute GPU energy to whatever runs are active, every two seconds.
        let me = self.clone();
        tokio::spawn(async move {
            let mut last = std::time::Instant::now();
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let dt = last.elapsed().as_secs_f64();
                last = std::time::Instant::now();
                let watts = me.monitor.last()["gpu"]["power_w"].as_f64();
                let active: Vec<Arc<Run>> = me.runs.lock().unwrap().iter().filter(|r| r.active()).cloned().collect();
                if let (Some(w), false) = (watts, active.is_empty()) {
                    for r in &active {
                        *r.energy_j.lock().unwrap() += w * dt / active.len() as f64;
                        r.power_seen.store(true, Ordering::SeqCst);
                    }
                }
            }
        });
        // Check which backends are up and which models are downloaded, then load
        // the always-resident ones. Re-check every 30 seconds.
        let me = self.clone();
        tokio::spawn(async move {
            me.refresh_availability().await;
            let r = me.clone();
            me.scheduler.warm_residents(move |id| r.router.usable(id));
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                me.refresh_availability().await;
            }
        });
        let (specs, ws) = {
            let c = self.cfg.read().unwrap();
            (c.mcp.clone(), c.workspace.clone())
        };
        let offline = self.offline.load(std::sync::atomic::Ordering::SeqCst);
        for spec in specs {
            let me = self.clone();
            let ws = ws.clone();
            tokio::spawn(async move {
                match McpClient::start_with(&spec, &ws, offline).await {
                    Ok(c) => {
                        me.bus.log("info", format!("MCP server {}: {} tools.", c.name, c.tools().len()));
                        me.mcp.lock().unwrap().push(Arc::new(c));
                    }
                    Err(e) => me.bus.log("warn", format!("MCP server {} didn't start: {e}", spec.name)),
                }
            });
        }
    }

    /// Ask every backend which models it has, and mark each model ready,
    /// missing (backend up, model not downloaded), offline or disabled.
    /// Ask Ollama about each ready model: its exact layout, for memory
    /// estimates, and whether it supports tools. With `require_tools` on, a
    /// model that can't make tool calls is marked "no_tools" and gets no work:
    /// the model check found its tool calls unusable, or (not checked yet)
    /// Ollama says it has no tool support.
    async fn learn_from_ollama(&self, models: &[crate::config::ModelSpec], status: &mut HashMap<String, String>) {
        let (backends, require) = {
            let c = self.cfg.read().unwrap();
            (c.backends.clone(), c.require_tools)
        };
        let checked: HashMap<String, bool> = crate::doctor::latest(self)["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["tool_calls"].is_string())
            .filter_map(|r| Some((r["model"].as_str()?.to_string(), r["tool_calls"] == "broken" && r["native_tools"] != "works")))
            .collect();
        let mut layouts = vec![];
        let ready: Vec<&crate::config::ModelSpec> = models.iter().filter(|m| status.get(&m.id).map(String::as_str) == Some("ready")).collect();
        for m in ready {
            let show = match backends.iter().find(|b| b.id == m.backend && b.kind == "ollama") {
                Some(b) => crate::arch::ollama(&b.url, &m.model).await,
                None => None,
            };
            if let Some(a) = show.and_then(|s| s.arch) {
                if m.layers.is_none() || m.kv_heads.is_none() || m.head_dim.is_none() {
                    layouts.push((m.id.clone(), a));
                }
            }
            let cant = match checked.get(&m.id) {
                Some(&broken) => broken,
                None => show.and_then(|s| s.tools) == Some(false),
            };
            if require && cant {
                status.insert(m.id.clone(), "no_tools".into());
            }
        }
        if layouts.is_empty() {
            return;
        }
        let mut cfg = self.cfg.write().unwrap();
        for (id, a) in layouts {
            if let Some(m) = cfg.models.iter_mut().find(|m| m.id == id) {
                m.layers.get_or_insert(a.layers);
                m.kv_heads.get_or_insert(a.kv_heads);
                m.head_dim.get_or_insert(a.head_dim);
            }
        }
        cfg.upgrade_old_contexts();
    }

    /// Ask Ollama how much of each loaded model is on the GPU. A model that
    /// didn't fit is partly run on the CPU, quietly and much slower: say so
    /// once when it starts, and keep it on the Models page while it lasts.
    async fn check_spill(&self, models: &[crate::config::ModelSpec]) {
        let backends: Vec<_> = self.cfg.read().unwrap().backends.iter().filter(|b| b.kind == "ollama").cloned().collect();
        let Ok(http) = reqwest::Client::builder().timeout(std::time::Duration::from_secs(3)).build() else { return };
        let mut now = HashMap::new();
        for b in backends {
            let Ok(r) = http.get(format!("{}/api/ps", b.url.trim_end_matches('/'))).send().await else { continue };
            let Ok(j) = r.json::<Value>().await else { continue };
            for (id, share) in spilled(&j, models.iter().filter(|m| m.backend == b.id)) {
                now.insert(id, share);
            }
        }
        let before = std::mem::replace(&mut *self.on_cpu.write().unwrap(), now.clone());
        for (id, share) in now {
            if !before.contains_key(&id) {
                self.bus.emit(json!({"type": "spill", "model": id, "cpu": share,
                    "text": format!("{id} didn't fit in the GPU: {}% of it runs on the CPU, which makes it several times slower. Give it less context, or close other programs using the GPU.", (share * 100.0).round())}));
            }
        }
    }

    pub async fn refresh_availability(&self) -> HashMap<String, String> {
        let mut listed: HashMap<String, Result<Vec<String>, String>> = HashMap::new();
        for (id, b) in self.scheduler.backends() {
            let r = tokio::time::timeout(std::time::Duration::from_secs(5), b.list_models()).await;
            listed.insert(id, match r {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err("timed out".into()),
            });
        }
        let models = self.cfg.read().unwrap().models.clone();
        // A machine whose GPU stopped answering gets no work until it's back:
        // its models would crawl on the CPU or fail.
        let down = crate::cluster::gpu_down(self);
        let mut next = HashMap::new();
        for m in &models {
            let s = if !m.enabled {
                "disabled"
            } else if down.contains(&self.scheduler.machine_of(&m.id)) {
                "gpu-down"
            } else {
                match listed.get(&m.backend) {
                    Some(Ok(v)) if has_model(v, &m.model) => "ready",
                    Some(Ok(_)) => "missing",
                    _ => "offline",
                }
            };
            next.insert(m.id.clone(), s.to_string());
        }
        self.learn_from_ollama(&models, &mut next).await;
        self.check_spill(&models).await;
        let changed = *self.availability.read().unwrap() != next;
        if changed {
            *self.availability.write().unwrap() = next.clone();
            self.bus.emit(json!({"type": "availability", "models": next}));
        }
        next
    }

    pub fn model(&self, id: &str) -> Result<ModelSpec> {
        Ok(self.cfg.read().unwrap().model(id)?.clone())
    }

    pub fn mcp_clients(&self) -> Vec<Arc<McpClient>> {
        self.mcp.lock().unwrap().clone()
    }

    /// Every model request goes through here so the governor sees it.
    pub async fn chat(&self, model: &ModelSpec, messages: &[Value], opts: ChatOpts) -> Result<ChatResult> {
        self.governor.acquire().await;
        let r = self.scheduler.backend_for(model).chat(model, messages, opts).await;
        self.governor.release();
        r
    }

    pub async fn chat_streaming(&self, model: &ModelSpec, messages: &[Value], schema: Option<Value>, run_id: &str, step_id: &str) -> Result<ChatResult> {
        self.chat_streaming_tools(model, messages, schema, None, None, run_id, step_id).await
    }

    /// Whether to offer this model native tool calls: on unless its config says
    /// `"native_tools": false` or it already told us it can't.
    pub fn native_tools(&self, model: &ModelSpec) -> bool {
        model.native_tools.unwrap_or(true) && !self.no_native_tools.lock().unwrap().contains(&model.id)
    }

    /// Remember that a model can't do native tool calls (its server said so).
    pub fn mark_no_native_tools(&self, model_id: &str) {
        self.no_native_tools.lock().unwrap().insert(model_id.to_string());
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn chat_streaming_tools(&self, model: &ModelSpec, messages: &[Value], schema: Option<Value>, tools: Option<Value>, temperature: Option<f64>, run_id: &str, step_id: &str) -> Result<ChatResult> {
        let bus = self.bus.clone();
        let run_id_owned = run_id.to_string();
        let (run_id, step_id, mid) = (run_id.to_string(), step_id.to_string(), model.id.clone());
        let on_token = Arc::new(move |t: &str| {
            bus.emit(json!({"type": "token", "runId": run_id, "stepId": step_id, "model": mid, "text": t}));
        });
        let doubt = self.cfg.read().unwrap().doubt.enabled;
        let r = self.chat(model, messages, ChatOpts { schema, tools, temperature, on_token: Some(on_token), logprobs: doubt, ..Default::default() }).await;
        if let (Ok(res), Some(run)) = (&r, self.runs.lock().unwrap().iter().find(|x| x.id == run_id_owned).cloned()) {
            run.tokens_in.fetch_add(crate::budget::tokens(messages) as u64, Ordering::SeqCst);
            run.tokens_out.fetch_add(res.tokens, Ordering::SeqCst);
        }
        r
    }

    /// Context compaction, done by the fast lobe.
    pub async fn summarize(&self, text: &str) -> Result<String> {
        let route = self.router.route("fast")?;
        let model = self.model(&route.model)?;
        self.scheduler.acquire(&route.model, route.adapter.as_deref()).await?;
        let r = self
            .chat(
                &model,
                &[
                    json!({"role": "system", "content": "[[ocadox:compact]] Summarize this agent transcript in under 150 words. Keep file names, decisions, errors and what is left to do."}),
                    json!({"role": "user", "content": text}),
                ],
                ChatOpts { max_tokens: Some(400), ..Default::default() },
            )
            .await;
        self.scheduler.release(&route.model);
        Ok(r?.text.trim().to_string())
    }

    /// A commit message for a diff, by the fast lobe: a subject line of at
    /// most 72 characters and a short body. Falls back to the task's first line.
    pub async fn write_up(&self, task: &str, diff: &str) -> (String, String) {
        let fallback = || (task.lines().next().unwrap_or("Changes from Ocadox").trim().chars().take(72).collect::<String>(), String::new());
        let Ok(route) = self.router.route("fast") else { return fallback() };
        let Ok(model) = self.model(&route.model) else { return fallback() };
        if self.scheduler.acquire(&route.model, route.adapter.as_deref()).await.is_err() {
            return fallback();
        }
        let clipped: String = diff.chars().take(12000).collect();
        let r = self
            .chat(
                &model,
                &[
                    json!({"role": "system", "content": "[[ocadox:commit]] Write a git commit message for this change. First line: what it does, in the imperative, at most 72 characters, no period. Then a blank line and up to 5 short lines saying what changed and why, plain text. Describe only what the diff shows. Reply with the message only."}),
                    json!({"role": "user", "content": format!("Task: {task}\n\nDiff:\n{clipped}")}),
                ],
                ChatOpts { max_tokens: Some(300), ..Default::default() },
            )
            .await;
        self.scheduler.release(&route.model);
        let Ok(r) = r else { return fallback() };
        let no_think = regex::Regex::new(r"(?s)<think>.*?</think>").map(|re| re.replace_all(&r.text, "").to_string()).unwrap_or(r.text.clone());
        let text = no_think.trim().trim_matches('`').trim().to_string();
        let mut lines = text.lines();
        let subject: String = lines.next().unwrap_or("").trim().trim_end_matches('.').chars().take(72).collect();
        if subject.len() < 4 {
            return fallback();
        }
        let body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
        (subject, body)
    }

    fn run(&self, id: &str) -> Result<Arc<Run>> {
        self.runs.lock().unwrap().iter().find(|r| r.id == id).cloned().ok_or_else(|| anyhow!("No run {id}."))
    }

    // ---- API ----------------------------------------------------------------

    /// Dispatch an API call by name. Arguments are positional JSON values.
    pub async fn call(self: &Arc<Self>, method: &str, args: Vec<Value>) -> Result<Value> {
        let s = |i: usize| args.get(i).and_then(Value::as_str).unwrap_or("").to_string();
        let b = |i: usize| args.get(i).and_then(Value::as_bool).unwrap_or(false);
        match method {
            "state" => Ok(self.state()),
            "startRun" => {
                let opts = RunOpts::from_json(args.get(1).unwrap_or(&Value::Null));
                let run = self.start_run_opts(&s(0), opts)?;
                Ok(json!({"runId": run.id}))
            }
            "commands" => Ok(crate::hooks::list(self)),
            "doctorLatest" => Ok(crate::doctor::latest(self)),
            "tune" => Ok(crate::tune::write(&self.cfg.read().unwrap())),
            "doctor" => {
                if self.runs.lock().unwrap().iter().any(|r| r.active()) {
                    bail!("A run is going. The check loads each model in turn, so try again when it's done.");
                }
                let ids: Vec<String> = args.first().and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                self.begin_job("model check")?;
                let me = self.clone();
                tokio::spawn(async move {
                    me.bus.emit(json!({"type": "doctor", "state": "running"}));
                    let bus = me.bus.clone();
                    let r = crate::doctor::run(&me, &ids, |res| bus.emit(json!({"type": "doctor", "state": "progress", "result": res}))).await;
                    match r {
                        Ok(report) => me.bus.emit(json!({"type": "doctor", "state": "done", "report": report})),
                        Err(e) => me.bus.emit(json!({"type": "doctor", "state": "failed", "error": e.to_string()})),
                    }
                    *me.job.lock().unwrap() = None;
                });
                Ok(json!({"ok": true}))
            }
            "schedules" => Ok(crate::schedules::list(self)),
            "saveSchedules" => crate::schedules::save(self, args.first().unwrap_or(&Value::Null)),
            "runSchedule" => {
                let s = self.cfg.read().unwrap().schedules.iter().find(|x| x.name == s(0)).cloned().ok_or_else(|| anyhow!("No scheduled task named {}.", s(0)))?;
                Ok(json!({"runId": crate::schedules::start_now(self, &s)?}))
            }
            "setParallel" => {
                let n = args.first().and_then(Value::as_u64).unwrap_or(1).clamp(1, 4) as usize;
                let mut c = self.cfg.write().unwrap();
                c.parallel_runs = n;
                c.persist(|raw| raw["parallel_runs"] = json!(n));
                Ok(json!({"parallel_runs": n}))
            }
            "indexStatus" => {
                let me = self.clone();
                Ok(tokio::task::spawn_blocking(move || crate::search::status(&me)).await?)
            }
            "findCode" => {
                let ws = self.cfg.read().unwrap().workspace.clone();
                let hits = crate::search::find(self, &ws, &s(0), 10).await;
                Ok(json!(hits.iter().map(|(c, sc)| json!({"path": c.path, "start": c.start, "end": c.end, "score": sc, "text": c.text})).collect::<Vec<_>>()))
            }
            "lessons" => Ok(json!({"lessons": crate::context::lessons(self)})),
            "addLesson" => Ok(json!({"lessons": crate::context::add_lesson(self, &s(0))?})),
            "removeLesson" => Ok(json!({"lessons": crate::context::remove_lesson(self, args.first().and_then(Value::as_u64).unwrap_or(u64::MAX) as usize)?})),
            "instructions" => {
                let root = std::path::PathBuf::from(&self.cfg.read().unwrap().workspace);
                let files: Vec<Value> = crate::context::instruction_files(&root, &[]).into_iter().map(|(n, t)| json!({"name": n, "chars": t.len()})).collect();
                Ok(json!({"files": files}))
            }
            "approvePlan" => {
                let r = self.run(&s(0))?;
                *r.plan_answer.lock().unwrap() = Some(json!({"action": "approve", "steps": args.get(1).cloned().unwrap_or(Value::Null)}));
                Ok(json!({"ok": true}))
            }
            "replan" => {
                let r = self.run(&s(0))?;
                *r.plan_answer.lock().unwrap() = Some(json!({"action": "replan", "feedback": s(1)}));
                Ok(json!({"ok": true}))
            }
            "say" => {
                let r = self.run(&s(0))?;
                let text = s(1).trim().to_string();
                if text.is_empty() {
                    bail!("Write a message first.");
                }
                if !r.active() {
                    bail!("That run has finished. Send a follow-up instead.");
                }
                r.board.lock().unwrap().messages.push(text.clone());
                self.bus.emit(json!({"type": "note", "runId": r.id, "text": text, "from": "you"}));
                Ok(json!({"ok": true}))
            }
            "followUp" => {
                let prev = self.run(&s(0))?;
                let run = self.follow_up(&prev, &s(1)).await?;
                Ok(json!({"runId": run.id}))
            }
            "stopRun" => {
                let r = self.run(&s(0))?;
                r.stop.store(true, Ordering::SeqCst);
                self.approvals.deny_all_for(&r.id);
                Ok(json!({"ok": true}))
            }
            "approve" => {
                self.approvals.answer(&s(0), b(1), b(2));
                Ok(json!({"ok": true}))
            }
            "setGovernor" => Ok(self.set_governor(args.first().cloned().unwrap_or(json!({})))),
            "pin" => self.pin(&s(0), args.get(1).and_then(Value::as_str)),
            "setRouting" => self.set_routing(&s(0)),
            "mediaStatus" => Ok(crate::media::status(self)),
            "artStatus" => Ok(crate::art::status(self)),
            "audioStatus" => Ok(crate::audio::status(self)),
            "keepPlan" => Ok(crate::keep::plan(self)),
            "messagesStatus" => Ok(crate::messages::status(self)),
            "connections" => Ok(crate::connections::list(self)),
            // connectionAdd(id, {SECRET: value, ...})
            "connectionAdd" => {
                let secrets = args.get(1).and_then(Value::as_object).cloned().unwrap_or_default();
                crate::connections::add(self, &s(0), &secrets).await
            }
            // runInfo(id): where a task is; with no id, the latest ones.
            "runInfo" => {
                let runs = self.runs.lock().unwrap().clone();
                if s(0).is_empty() {
                    return Ok(json!(runs.iter().rev().take(10).map(|r| json!({"id": r.id, "state": r.state(), "task": r.task.lines().next().unwrap_or(""), "mode": r.mode, "agent": r.agent, "active": r.active()})).collect::<Vec<_>>()));
                }
                let r = runs.iter().rev().find(|r| r.id.starts_with(&s(0))).cloned().ok_or_else(|| anyhow!("There's no task {}.", s(0)))?;
                let diff = if r.mode == "build" && !r.active() { r.sandbox.diff().await } else { String::new() };
                let files = diff.lines().filter(|l| l.starts_with("diff --git ")).count();
                let added = diff.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count();
                let removed = diff.lines().filter(|l| l.starts_with('-') && !l.starts_with("---")).count();
                let answer = r.answer.lock().unwrap().clone();
                let error = r.error.lock().unwrap().clone();
                Ok(json!({"id": r.id, "state": r.state(), "task": r.task, "mode": r.mode, "agent": r.agent, "active": r.active(), "answer": answer, "error": error, "files": files, "added": added, "removed": removed}))
            }
            "mcpSearch" => crate::connections::search(self, &s(0)).await,
            // mcpInstall(registry name, "npx"|"uv"|"docker"|"hosted", {answers})
            "mcpInstall" => {
                let values = args.get(2).and_then(Value::as_object).cloned().unwrap_or_default();
                crate::connections::install(self, &s(0), &s(1), &values).await
            }
            "connectionUrl" => crate::connections::add_url(self, &s(0), &s(1), &s(2)).await,
            "connectionLogin" => crate::connections::login(self, &s(0)).await,
            "connectionRemove" => {
                crate::connections::remove(self, &s(0))?;
                Ok(json!({"removed": s(0)}))
            }
            "messagesToken" => crate::messages::set_token(self, &s(0)),
            "messagesPair" => Ok(json!({"code": crate::messages::pair_code(self)})),
            "webRead" => {
                let (answer, _) = crate::web::read(self, "app", None, &s(0), &s(1)).await?;
                Ok(json!({"text": answer}))
            }
            "deskList" => Ok(json!({"text": crate::workers::desk_tool(self, &s(0), "list", "", "")?, "dir": crate::workers::desk(self, &s(0))})),
            "workers" => Ok(json!({"workers": crate::workers::list(self), "templates": crate::workers::TEMPLATES.iter().map(|t| json!({"name": t.0, "role": t.1})).collect::<Vec<_>>()})),
            // workerNew(name, template, role?, instructions?)
            "workerNew" => crate::workers::create(self, &s(0), &s(1), &s(2), &s(3)),
            "workerAsk" => Ok(json!({"runId": crate::workers::ask(self, &s(0), &s(1), b(2))?})),
            "workerTeach" => Ok(json!({"text": crate::workers::remember(self, &s(0), &s(1), "owner")?})),
            "workerMemory" => crate::workers::memory_json(self, &s(0)),
            "workerForget" => Ok(json!({"text": crate::workers::forget(self, &s(0), args.get(1).and_then(Value::as_u64).unwrap_or(0) as usize)?})),
            // workerRoutine(name, days, "HH:MM", task)
            "workerRoutine" => crate::workers::add_routine(self, &s(0), &s(1), &s(2), &s(3)),
            "workerRemove" => {
                crate::workers::remove(self, &s(0))?;
                Ok(json!({"removed": s(0)}))
            }
            "workerLog" => Ok(json!(crate::workers::log(self, &s(0), 50))),
            // keepModels([ids]): keep exactly these loaded; [] stops keeping any.
            "keepModels" => {
                let ids: Vec<String> = match args.first() {
                    Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
                    Some(Value::String(s)) => s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
                    _ => vec![],
                };
                crate::keep::apply(self, &ids).await
            }
            "setMusicUrl" => {
                let url = s(0).trim().trim_end_matches('/').to_string();
                if !url.is_empty() {
                    crate::net::model_server(&url, false)?;
                }
                self.cfg.write().unwrap().audio.music_url = url.clone();
                self.cfg.read().unwrap().persist(|raw| raw["audio"]["music_url"] = json!(url));
                Ok(crate::audio::status(self))
            }
            // Voice and music setup downloads several GB: it runs in the background.
            "audioSetup" => {
                let ids: Vec<String> = match args.first() {
                    Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
                    Some(Value::String(s)) => s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
                    _ => vec![],
                };
                if ids.is_empty() {
                    bail!("Say which to set up: voice, music or both.");
                }
                let me = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = crate::audio::setup(&me, &ids).await {
                        me.bus.emit(json!({"type": "media", "state": "error", "error": e.to_string()}));
                    }
                });
                Ok(json!({"started": true}))
            }
            "copyInfo" => Ok(crate::copy::info(self)),
            "copyMake" => crate::copy::make(self).await,
            "copyBack" => crate::copy::back(self).await,
            "copyUpdate" => crate::copy::update(self).await,
            "setArtApp" => {
                let path = s(0).trim().trim_matches('"').to_string();
                self.cfg.write().unwrap().art.app = path.clone();
                self.cfg.read().unwrap().persist(|raw| raw["art"]["app"] = json!(path));
                Ok(crate::art::status(self))
            }
            // Downloads take a while: they run in the background and report "media" events.
            "mediaSetup" => {
                let ids: Vec<String> = match args.first() {
                    Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
                    Some(Value::String(s)) => s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
                    _ => vec![],
                };
                if ids.is_empty() {
                    bail!("Say which to set up: fast-image, quality-image, fast-video or quality-video.");
                }
                let me = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = crate::media::setup(&me, &ids).await {
                        me.bus.emit(json!({"type": "media", "state": "error", "error": e.to_string()}));
                    }
                });
                Ok(json!({"started": true}))
            }
            "mediaQuality" => {
                let (kind, q) = (s(0), s(1));
                if !["image", "video"].contains(&kind.as_str()) || !["fast", "quality"].contains(&q.as_str()) {
                    bail!("Use mediaQuality(image|video, fast|quality).");
                }
                {
                    let mut c = self.cfg.write().unwrap();
                    if kind == "image" { c.media.image_quality = q.clone() } else { c.media.video_quality = q.clone() }
                }
                self.cfg.read().unwrap().persist(|raw| raw["media"][format!("{kind}_quality")] = json!(q));
                Ok(crate::media::status(self))
            }
            "preview" => Ok(serde_json::to_value(self.router.route(&s(0))?)?),
            "diff" => {
                let r = self.run(&s(0))?;
                Ok(json!({"diff": r.sandbox.diff().await, "doubts": self.flagged(&r)}))
            }
            "undo" => {
                let r = self.run(&s(0))?;
                let ok = r.sandbox.undo().await;
                if ok && !r.is_replay {
                    let last = r.board.lock().unwrap().steps.iter().rev().find(|s| s.status == "done" && s.checkpoint.is_some()).cloned();
                    if let Some(s) = last {
                        self.ledger.outcome(&r.id, &s.id, s.model.as_deref().unwrap_or(""), &s.kind, "undone");
                    }
                }
                Ok(json!({"ok": ok, "diff": r.sandbox.diff().await}))
            }
            "redo" => {
                let r = self.run(&s(0))?;
                let ok = r.sandbox.redo().await;
                Ok(json!({"ok": ok, "diff": r.sandbox.diff().await}))
            }
            "complete" => {
                let a = args.first().cloned().unwrap_or(json!({}));
                let spec = self.cfg.read().unwrap().autocomplete.clone();
                if !spec.enabled {
                    return Ok(json!({"text": "", "why": "Autocomplete is turned off (autocomplete.enabled)."}));
                }
                let resident = self.scheduler.resident();
                let busy = self.runs.lock().unwrap().iter().any(|r| r.active());
                // Never swap models for a keystroke while a run is working.
                let pick = match &spec.model {
                    Some(m) => Some(m.clone()),
                    None => {
                        let cfg = self.cfg.read().unwrap();
                        let mut c: Vec<(&crate::config::ModelSpec, f64)> = cfg
                            .models
                            .iter()
                            .filter(|m| m.enabled && resident.contains_key(&m.id))
                            .map(|m| (m, m.skills.get("fast").copied().unwrap_or(0.0).max(m.skills.get("code").copied().unwrap_or(0.0) * 0.9)))
                            .collect();
                        c.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap_or(std::cmp::Ordering::Equal));
                        c.first().map(|x| x.0.id.clone())
                    }
                };
                let Some(id) = pick else { return Ok(json!({"text": "", "why": "No model is loaded to complete with. Set autocomplete.model, or keep a fast model resident."})) };
                if busy && !resident.contains_key(&id) {
                    return Ok(json!({"text": "", "why": "A run is using the GPU."}));
                }
                let m = self.model(&id)?;
                let tail = |t: &str, n: usize| t.chars().rev().take(n).collect::<Vec<_>>().into_iter().rev().collect::<String>();
                let prefix = tail(a["prefix"].as_str().unwrap_or(""), 6000);
                let suffix: String = a["suffix"].as_str().unwrap_or("").chars().take(2000).collect();
                let text = self.scheduler.backend_for(&m).complete(&m, &prefix, &suffix, spec.max_tokens).await?;
                Ok(json!({"text": text, "model": id}))
            }
            "github" => Ok(crate::github::status(self).await),
            "setupScan" => Ok(crate::setup::scan(self).await),
            "phone" => self.phone_access(args.first().and_then(Value::as_bool)).await,
            "network" => Ok(crate::net::report(self)),
            "machines" => Ok(crate::cluster::status(self)),
            "packExport" => {
                let o = args.get(2).cloned().unwrap_or(json!({}));
                crate::pack::export(self, &s(0), &s(1), crate::pack::Parts::from_json(&o))
            }
            "benchShare" => crate::leaderboard::share(self, None),
            "benchSend" => {
                let r = crate::leaderboard::share(self, None)?;
                crate::leaderboard::send(self, &r["submission"]).await
            }
            "compareLatest" => {
                let dir = self.cfg.read().unwrap().state_dir().join("compare");
                let mut f: Vec<_> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
                f.sort();
                match f.last() {
                    Some(p) => {
                        let r: Value = serde_json::from_str(&std::fs::read_to_string(p)?)?;
                        Ok(json!({"report": r, "markdown": crate::compare::markdown(&r)}))
                    }
                    None => Ok(Value::Null),
                }
            }
            "packPreview" => crate::pack::preview(std::path::Path::new(&s(0))),
            "packImport" => {
                let o = args.get(1).cloned().unwrap_or(json!({}));
                crate::pack::import(self, std::path::Path::new(&s(0)), crate::pack::Parts::from_json(&o)).await
            }
            "packUpload" => {
                // From the app's file picker: save it under .ocadox/packs, return the path.
                let name: String = s(0).chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect();
                let raw = s(1);
                let b64 = raw.split_once(',').map(|x| x.1).unwrap_or(&raw);
                let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.trim()).map_err(|_| anyhow!("That file couldn't be read."))?;
                let dir = self.cfg.read().unwrap().state_dir().join("packs");
                std::fs::create_dir_all(&dir)?;
                let p = dir.join(if name.ends_with(".ocadoxpack") { name } else { format!("{name}.ocadoxpack") });
                std::fs::write(&p, bytes)?;
                Ok(json!({"path": p.to_string_lossy()}))
            }
            "addMachine" => crate::cluster::add(self, &s(0), &s(1)).await,
            "removeMachine" => {
                crate::cluster::remove(self, &s(0))?;
                Ok(crate::cluster::status(self))
            }
            "docsStatus" => {
                let ws = self.cfg.read().unwrap().workspace.clone();
                Ok(tokio::task::spawn_blocking(move || crate::docs::status(&ws)).await?)
            }
            "docsSearch" => {
                let (ws, state) = {
                    let c = self.cfg.read().unwrap();
                    (c.workspace.clone(), c.state_dir())
                };
                let (p, q) = (s(1), s(0));
                Ok(json!({"text": tokio::task::spawn_blocking(move || crate::docs::search(&ws, &state, &p, &q)).await?}))
            }
            "setOffline" => {
                let on = b(0);
                {
                    let mut c = self.cfg.write().unwrap();
                    c.offline = on;
                    c.persist(|raw| raw["offline"] = json!(on));
                }
                self.offline.store(on, Ordering::SeqCst);
                self.bus.emit(json!({"type": "config", "state": "offline", "offline": on}));
                Ok(crate::net::report(self))
            }
            "setLocalGpu" => {
                let on = b(0);
                if !on {
                    let elsewhere = {
                        let c = self.cfg.read().unwrap();
                        c.models.iter().any(|m| m.enabled && c.backends.iter().any(|bk| bk.id == m.backend && bk.machine.is_some()))
                    };
                    if !elsewhere {
                        bail!("Add a machine with models first (Limits > Machines), so there's somewhere for your models to run.");
                    }
                }
                {
                    let mut c = self.cfg.write().unwrap();
                    c.local_gpu = on;
                    // Models have to run somewhere.
                    if !on {
                        c.remote_gpus = true;
                    }
                    c.persist(|raw| {
                        raw["local_gpu"] = json!(on);
                        if !on {
                            raw["remote_gpus"] = json!(true);
                        }
                    });
                }
                if !on {
                    // Free this computer's GPU now.
                    let here: Vec<String> = self.scheduler.resident().keys().filter(|id| self.scheduler.machine_of(id) == "local").cloned().collect();
                    for id in here {
                        let _ = self.scheduler.unload(&id).await;
                    }
                }
                self.bus.emit(json!({"type": "config", "state": "local_gpu", "local_gpu": on}));
                Ok(crate::cluster::status(self))
            }
            "setModelsRunOn" => {
                // "here" (this computer), "elsewhere" (your VPS or rented GPUs), or "both".
                let to = s(0);
                let (here, away) = match to.as_str() {
                    "here" => (true, false),
                    "elsewhere" => (false, true),
                    "both" => (true, true),
                    _ => bail!("Choose where models run: here, elsewhere or both."),
                };
                if away && self.cfg.read().unwrap().machines.is_empty() {
                    bail!("Add your VPS or rented GPU first (Limits > Machines, or `ocadox machines add`), so there's somewhere else for your models to run.");
                }
                {
                    let mut c = self.cfg.write().unwrap();
                    c.remote_gpus = away;
                    c.persist(|raw| raw["remote_gpus"] = json!(away));
                }
                // The rest (checks, freeing this GPU) is setLocalGpu's.
                Box::pin(self.call("setLocalGpu", vec![json!(here)])).await
            }
            "setMachineSpeed" => {
                let id = s(0);
                let speed = args.get(1).and_then(Value::as_f64).filter(|v| *v > 0.0 && *v <= 1.0).ok_or_else(|| anyhow!("Speed is from 0.05 (much slower) to 1 (as fast as this computer)."))?.max(0.05);
                {
                    let mut c = self.cfg.write().unwrap();
                    let m = c.machines.iter_mut().find(|m| m.id == id).ok_or_else(|| anyhow!("There's no machine {id}."))?;
                    m.speed = Some(speed);
                    c.persist(|raw| {
                        if let Some(list) = raw["machines"].as_array_mut() {
                            for m in list.iter_mut().filter(|m| m["id"] == id.as_str()) {
                                m["speed"] = json!(speed);
                            }
                        }
                    });
                }
                Ok(crate::cluster::status(self))
            }
            "setupApply" => {
                let ids: Vec<String> = args.first().and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                crate::setup::apply(self, &ids).await
            }
            "pullModels" => {
                let names: Vec<String> = args.first().and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                self.begin_job("download")?;
                let me = self.clone();
                tokio::spawn(async move {
                    let r = crate::setup::pull(&me, &names).await;
                    me.bus.emit(json!({"type": "pull", "status": if r.is_ok() { "all-done" } else { "failed" }, "error": r.err().map(|e| e.to_string())}));
                    *me.job.lock().unwrap() = None;
                });
                Ok(json!({"ok": true}))
            }
            "fromIssue" => {
                let opts = RunOpts::from_json(args.get(1).unwrap_or(&Value::Null));
                let run = crate::github::from_issue(self, &s(0), opts).await?;
                Ok(json!({"runId": run.id, "task": run.task}))
            }
            "openPr" => {
                let r = self.run(&s(0))?;
                crate::github::open_pr(self, &r).await
            }
            "reviewPr" => {
                let run = crate::github::review_pr(self, &s(0)).await?;
                Ok(json!({"runId": run.id, "task": run.task}))
            }
            "postReview" => {
                let r = self.run(&s(0))?;
                crate::github::post_review(self, &r).await
            }
            "hunks" => {
                let r = self.run(&s(0))?;
                Ok(json!(crate::patch::parse(&r.sandbox.diff().await)))
            }
            // Accept changes one at a time (from the editor): staged in your
            // project, and the run stays open for the rest.
            "folders" => Ok(json!(crate::folders::list(&self.cfg.read().unwrap().workspace))),
            "folderBrowse" => {
                let ws = self.cfg.read().unwrap().workspace.clone();
                let path = args.first().and_then(Value::as_str).filter(|p| !p.trim().is_empty()).map(String::from).unwrap_or(ws);
                crate::projects::browse(&path)
            }
            "recentFolders" => Ok(crate::projects::recent_json(&self.cfg.read().unwrap().workspace)),
            "skills" => Ok(json!(crate::skills::list(self).iter().map(|k| k.to_json()).collect::<Vec<_>>())),
            "saveSkill" => {
                let path = crate::skills::save(self, &s(0), &s(1), &s(2), args.get(3).and_then(Value::as_bool).unwrap_or(false))?;
                Ok(json!({"path": path}))
            }
            "benchmarkStatus" => Ok(crate::benchmark::status(self).await),
            "benchmarkStart" => {
                let o = args.first().cloned().unwrap_or(json!({}));
                let languages: Vec<String> = o["languages"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_else(|| crate::benchmark::LANGUAGES.iter().map(|l| l.to_string()).collect());
                crate::benchmark::start(
                    self,
                    crate::benchmark::Options { languages, limit: o["limit"].as_u64().map(|n| n as usize), model: o["model"].as_str().filter(|m| !m.is_empty()).map(String::from), minutes: o["minutes"].as_u64().unwrap_or(15), fresh: o["fresh"].as_bool().unwrap_or(false), attempts: o["attempts"].as_u64().unwrap_or(1) as u32 },
                )?;
                Ok(json!({"started": true}))
            }
            "benchmarkStop" => {
                crate::benchmark::stop();
                Ok(Value::Null)
            }
            "agents" => Ok(json!(crate::agents::list(self)
                .into_iter()
                .map(|a| {
                    let mut v = a.to_json();
                    v["runs_on"] = json!(crate::agents::model_for(self, &a, if a.primary() { "code" } else { "reason" }));
                    v
                })
                .collect::<Vec<_>>())),
            "saveAgent" => {
                let off: Vec<String> = args.get(4).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                let path = crate::agents::save(self, &s(0), &s(1), &s(2), &s(3), &off, &s(5))?;
                Ok(json!({"path": path}))
            }
            "termStart" => crate::terminal::start(self, &s(0), Some(s(1).as_str())).await,
            "termInput" => crate::terminal::input(&s(0), &s(1)).await.map(|_| Value::Null),
            "termStop" => crate::terminal::stop(&s(0)).await.map(|_| Value::Null),
            "termOpen" => {
                let n = |i: usize, d: u64| args.get(i).and_then(Value::as_u64).unwrap_or(d).min(1000) as u16;
                crate::pty::open(self, &s(0), Some(s(1).as_str()), n(2, 100), n(3, 30))
            }
            "termWrite" => crate::pty::input(&s(0), &s(1)).map(|_| Value::Null),
            "termResize" => {
                let n = |i: usize| args.get(i).and_then(Value::as_u64).unwrap_or(0).min(1000) as u16;
                crate::pty::resize(&s(0), n(1), n(2)).map(|_| Value::Null)
            }
            "termClose" => crate::pty::close(&s(0)).map(|_| Value::Null),
            "termList" => Ok(crate::pty::list()),
            "runFile" => {
                // A picture, sound or video a run made (/image, /voice, ...), to show
                // in a chat. Only media, only from inside that run's copy of the project.
                let r = self.run(&s(0))?;
                let root = std::fs::canonicalize(r.sandbox.root()).map_err(|_| anyhow!("That run's files are gone."))?;
                let asked = std::path::PathBuf::from(s(1));
                let p = std::fs::canonicalize(if asked.is_absolute() { asked } else { root.join(asked) }).map_err(|_| anyhow!("There's no such file."))?;
                if !p.starts_with(&root) {
                    bail!("That file isn't part of this run.");
                }
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
                let mime = match ext.as_str() {
                    "png" => "image/png", "jpg" | "jpeg" => "image/jpeg", "webp" => "image/webp", "gif" => "image/gif",
                    "mp3" => "audio/mpeg", "wav" => "audio/wav", "ogg" => "audio/ogg", "m4a" => "audio/mp4", "flac" => "audio/flac",
                    "mp4" => "video/mp4", "webm" => "video/webm",
                    _ => bail!("Only pictures, sounds and videos can be shown here."),
                };
                let bytes = std::fs::read(&p)?;
                if bytes.len() > 25_000_000 {
                    bail!("That file is too big to show here ({} MB). Open it on the computer.", bytes.len() / 1_000_000);
                }
                Ok(json!({"mime": mime, "name": p.file_name().map(|n| n.to_string_lossy().to_string()), "data": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes)}))
            }
            "threads" => Ok(crate::threads::list(self)),
            "thread" => crate::threads::get(self, &s(0)),
            "threadSend" => crate::threads::send(self, &s(0), &s(1), &s(2), args.get(3).unwrap_or(&Value::Null)).await,
            "threadRename" => crate::threads::rename(self, &s(0), &s(1)).map(|_| json!({"ok": true})),
            "threadDelete" => crate::threads::delete(self, &s(0)).map(|_| json!({"ok": true})),
            "vpsList" => {
                let running = self.vps_jobs.lock().unwrap().clone();
                Ok(json!(crate::vps::list().into_iter().map(|v| {
                    let mut j = serde_json::to_value(&v).unwrap_or_default();
                    j["setting_up"] = json!(running.contains(&v.id));
                    j
                }).collect::<Vec<_>>()))
            }
            "vpsKey" => crate::vps::key().await,
            "vpsConnect" => crate::vps::connect(&s(0), &s(1), &s(2)).await,
            "vpsAdd" => {
                let port = args.get(2).and_then(Value::as_u64).unwrap_or(22) as u16;
                Ok(json!(crate::vps::add(&s(0), &s(1), port, &s(3), &s(4))?))
            }
            "vpsRemove" => crate::vps::remove(&s(0)).map(|_| json!({"removed": true})),
            "vpsCheck" => crate::vps::check(&crate::vps::get(&s(0))?).await,
            "vpsSetup" => {
                let opts: crate::vps::SetupOpts = args.get(1).cloned().map(serde_json::from_value).transpose()?.unwrap_or_default();
                crate::vps::setup(self.clone(), &s(0), opts)?;
                Ok(json!({"started": true}))
            }
            "vpsStatus" => crate::vps::status(&crate::vps::get(&s(0))?).await,
            "vpsModel" => crate::vps::model(self, &crate::vps::get(&s(0))?, &s(1), &s(2)).await,
            "vpsService" => crate::vps::service(&crate::vps::get(&s(0))?, &s(1), &s(2)).await.map(|m| json!({"message": m})),
            "vpsLogs" => crate::vps::logs(&crate::vps::get(&s(0))?, &s(1)).await.map(|l| json!({"log": l})),
            "vpsPush" => crate::vps::push(self, &crate::vps::get(&s(0))?).await,
            "vpsPull" => crate::vps::pull(self, &crate::vps::get(&s(0))?).await,
            "powerCapStatus" => Ok(crate::hw::powercap::status().await),
            "allowPowerCap" => crate::hw::powercap::allow(false).await.map(|m| json!({"message": m})),
            "commitMessage" => {
                let r = self.run(&s(0))?;
                let ws = self.cfg.read().unwrap().workspace.clone();
                // What's staged in your project (after a merge), else the run's own diff.
                let staged = crate::proc::run_str(&["git", "diff", "--cached"], Some(&ws), 30).await.out;
                let diff = if staged.trim().is_empty() { r.sandbox.diff().await } else { staged };
                let (subject, body) = self.write_up(&r.task, &diff).await;
                Ok(json!({"subject": subject, "body": body}))
            }
            "commit" => {
                let ws = self.cfg.read().unwrap().workspace.clone();
                let (subject, body) = (s(0), s(1));
                if subject.trim().is_empty() {
                    bail!("Write a commit message first.");
                }
                if crate::proc::run_str(&["git", "diff", "--cached", "--quiet"], Some(&ws), 30).await.code == 0 {
                    bail!("Nothing is staged. Merge the run's changes first.");
                }
                let mut argv = vec!["git", "commit", "-q", "-m", subject.trim()];
                if !body.trim().is_empty() {
                    argv.extend(["-m", body.trim()]);
                }
                let c = crate::proc::run_str(&argv, Some(&ws), 60).await;
                if c.code != 0 {
                    bail!("git couldn't commit: {}", if c.err.trim().is_empty() { c.out.trim() } else { c.err.trim() });
                }
                let id = crate::proc::run_str(&["git", "rev-parse", "--short", "HEAD"], Some(&ws), 10).await.out.trim().to_string();
                Ok(json!({"commit": id}))
            }
            "acceptHunks" => {
                let r = self.run(&s(0))?;
                let chosen: Vec<(String, usize)> = args
                    .get(1)
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|x| Some((x[0].as_str()?.to_string(), x[1].as_u64()? as usize))).collect())
                    .unwrap_or_default();
                let (ok, message) = r.sandbox.merge_hunks(&chosen).await;
                Ok(json!({"ok": ok, "message": message}))
            }
            "mergeHunks" => {
                let r = self.run(&s(0))?;
                let chosen: Vec<(String, usize)> = args
                    .get(1)
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|x| Some((x[0].as_str()?.to_string(), x[1].as_u64()? as usize))).collect())
                    .unwrap_or_default();
                let (ok, message) = r.sandbox.merge_hunks(&chosen).await;
                if ok {
                    self.outcome_for_steps(&r, "merged");
                    *r.state.lock().unwrap() = "merged".into();
                    crate::runstore::save(self, &r);
                    self.bus.emit(json!({"type": "run", "runId": r.id, "state": "merged", "detail": message}));
                }
                Ok(json!({"ok": ok, "message": message}))
            }
            "merge" => {
                let r = self.run(&s(0))?;
                let (ok, message) = r.sandbox.merge().await;
                if ok {
                    self.outcome_for_steps(&r, "merged");
                    *r.state.lock().unwrap() = "merged".into();
                    crate::runstore::save(self, &r);
                    self.bus.emit(json!({"type": "run", "runId": r.id, "state": "merged", "detail": message}));
                }
                Ok(json!({"ok": ok, "message": message}))
            }
            "discard" => {
                let r = self.run(&s(0))?;
                if r.state() != "merged" {
                    self.outcome_for_steps(&r, "discarded");
                }
                r.sandbox.discard().await;
                *r.state.lock().unwrap() = "discarded".into();
                crate::runstore::save(self, &r);
                self.bus.emit(json!({"type": "run", "runId": r.id, "state": "discarded"}));
                Ok(json!({"ok": true}))
            }
            "loadModel" => {
                let id = s(0);
                self.model(&id)?;
                let me = self.clone();
                tokio::spawn(async move {
                    match me.scheduler.acquire(&id, None).await {
                        Ok(()) => me.scheduler.release(&id),
                        Err(e) => me.bus.log("error", e.to_string()),
                    }
                });
                Ok(json!({"ok": true}))
            }
            "unloadModel" => {
                let id = s(0);
                let me = self.clone();
                tokio::spawn(async move {
                    let _ = me.scheduler.unload(&id).await;
                });
                Ok(json!({"ok": true}))
            }
            "recheck" => Ok(json!(self.refresh_availability().await)),
            "benchMine" => {
                let skill = if s(0).is_empty() { "code".to_string() } else { s(0) };
                let models: Vec<String> = args.get(1).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                let limit = args.get(2).and_then(Value::as_u64).unwrap_or(6) as usize;
                let models = if models.is_empty() { crate::bench::candidates(self, &skill, 4) } else { models };
                self.begin_job("benchmark")?;
                let me = self.clone();
                tokio::spawn(async move {
                    me.bus.emit(json!({"type": "bench", "state": "running", "skill": skill, "models": models}));
                    let bus = me.bus.clone();
                    // The app's button uses the practice tasks until you have finished tasks of your own.
                    let r = crate::bench::mine_from(&me, &skill, &models, limit, crate::bench::Source::Auto, |m, i, res| {
                        bus.emit(json!({"type": "bench", "state": "progress", "model": m, "index": i, "result": res}));
                    })
                    .await;
                    match r {
                        Ok(report) => me.bus.emit(json!({"type": "bench", "state": "done", "report": report})),
                        Err(e) => me.bus.emit(json!({"type": "bench", "state": "failed", "error": e.to_string()})),
                    }
                    *me.job.lock().unwrap() = None;
                });
                Ok(json!({"ok": true}))
            }
            "setTournament" => {
                let patch = args.first().cloned().unwrap_or(json!({}));
                {
                    let mut c = self.cfg.write().unwrap();
                    if let Some(v) = patch["enabled"].as_bool() {
                        c.tournament.enabled = v;
                    }
                    if let Some(v) = patch["size"].as_u64() {
                        c.tournament.size = (v as usize).clamp(2, 5);
                    }
                    if let Some(v) = patch["only_fixes"].as_bool() {
                        c.tournament.only_fixes = v;
                    }
                    if let Some(v) = patch["visual"].as_bool() {
                        c.tournament.visual = v;
                    }
                    if let Some(v) = patch["pick"].as_str() {
                        c.tournament.pick = if v == "you" { "you".into() } else { "auto".into() };
                    }
                }
                let t = self.cfg.read().unwrap().tournament.clone();
                let tv = serde_json::to_value(&t)?;
                self.cfg.read().unwrap().persist(|raw| raw["tournament"] = tv.clone());
                Ok(tv)
            }
            "design" => Ok(crate::design::status(self)),
            "setDesign" => {
                crate::design::save(self, &s(0))?;
                Ok(crate::design::status(self))
            }
            "addDesignImage" => {
                crate::design::add_image(self, &s(0), &s(1))?;
                Ok(crate::design::status(self))
            }
            "removeDesignImage" => {
                crate::design::remove_image(self, &s(0))?;
                Ok(crate::design::status(self))
            }
            "pickEntrant" => {
                let run = self.runs.lock().unwrap().iter().find(|r| r.id == s(0)).cloned().ok_or_else(|| anyhow!("That run isn't here any more."))?;
                let n = args.get(2).and_then(Value::as_u64).ok_or_else(|| anyhow!("Say which attempt to keep."))? as usize;
                *run.pick.lock().unwrap() = Some((s(1), n));
                Ok(json!({"ok": true}))
            }
            "nightStatus" => {
                let p = self.cfg.read().unwrap().state_dir().join("night.json");
                let hist: Value = std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!([]));
                let trainable: Vec<String> = self.cfg.read().unwrap().models.iter().filter(|m| m.train.is_some() && m.trained_from.is_none()).map(|m| m.id.clone()).collect();
                Ok(json!({"config": self.cfg.read().unwrap().night, "history": hist, "trainable": trainable, "job": *self.job.lock().unwrap()}))
            }
            "nightNow" => {
                if self.runs.lock().unwrap().iter().any(|r| r.active()) {
                    bail!("A run is going. The night shift needs the GPU to itself; try again when it's done.");
                }
                self.begin_job("night shift")?;
                let me = self.clone();
                tokio::spawn(async move {
                    me.bus.emit(json!({"type": "night", "state": "running"}));
                    let r = crate::nightshift::run_once(&me).await;
                    *me.job.lock().unwrap() = None;
                    match r {
                        Ok(s) => me.bus.emit(json!({"type": "night", "state": "done", "summary": s})),
                        Err(e) => me.bus.emit(json!({"type": "night", "state": "failed", "error": e.to_string()})),
                    }
                });
                Ok(json!({"ok": true}))
            }
            "setNight" => {
                let patch = args.first().cloned().unwrap_or(json!({}));
                {
                    let mut c = self.cfg.write().unwrap();
                    if let Some(v) = patch["enabled"].as_bool() {
                        c.night.enabled = v;
                    }
                    if let Some(v) = patch["start"].as_str() {
                        c.night.start = v.into();
                    }
                    if let Some(v) = patch["end"].as_str() {
                        c.night.end = v.into();
                    }
                }
                let nv = serde_json::to_value(&self.cfg.read().unwrap().night)?;
                self.cfg.read().unwrap().persist(|raw| raw["night"] = nv.clone());
                Ok(nv)
            }
            "benchLatest" => {
                let p = self.cfg.read().unwrap().state_dir().join("bench").join("latest.json");
                Ok(std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null))
            }
            "benchApply" => {
                let p = self.cfg.read().unwrap().state_dir().join("bench").join("latest.json");
                let report: Value = serde_json::from_str(&std::fs::read_to_string(p)?)?;
                crate::bench::apply(self, &report)?;
                Ok(json!({"ok": true}))
            }
            "setEnabled" => {
                let (id, on) = (s(0), b(1));
                {
                    let mut c = self.cfg.write().unwrap();
                    let m = c.models.iter_mut().find(|m| m.id == id).ok_or_else(|| anyhow!("Unknown model \"{id}\""))?;
                    m.enabled = on;
                }
                self.cfg.read().unwrap().persist(|raw| {
                    if let Some(arr) = raw["models"].as_array_mut() {
                        for m in arr.iter_mut().filter(|m| m["id"] == id.as_str()) {
                            m["enabled"] = json!(on);
                        }
                    }
                });
                if !on {
                    let _ = self.scheduler.unload(&id).await;
                }
                Ok(json!(self.refresh_availability().await))
            }
            _ => bail!("Unknown API method {method}"),
        }
    }

    pub fn start_run(self: &Arc<Self>, task: &str) -> Result<Value> {
        let run = self.start_run_at(task, None, false)?;
        Ok(json!({"runId": run.id}))
    }

    /// Continue a finished run: start from its branch, show all its changes
    /// plus the new ones, and retire the old branch.
    pub async fn follow_up(self: &Arc<Self>, prev: &Arc<Run>, text: &str) -> Result<Arc<Run>> {
        if prev.active() {
            bail!("That run is still going. Send it a message instead.");
        }
        let text = text.trim();
        if text.is_empty() {
            bail!("Say what to do next.");
        }
        let head = prev.sandbox.head().await;
        let task = format!("{text}\n\n(This follows up an earlier task in the same session: \"{}\". Its changes are already in place.)", prev.task.lines().next().unwrap_or(""));
        // Same kind of task as before: its folder scope, agent and style carry over.
        let opts = RunOpts {
            base: head.clone(),
            keep_base: if head.is_some() { prev.sandbox.base() } else { None },
            source: Some("follow-up".into()),
            scope: (!prev.scope.is_empty()).then(|| prev.scope.clone()),
            agent: prev.agent.clone(),
            style: Some(prev.style.clone()),
            ..Default::default()
        };
        let run = self.start_run_opts(&task, opts)?;
        // The new branch already holds the old one's commits once it exists.
        let me = self.clone();
        let (prev, new) = (prev.clone(), run.clone());
        tokio::spawn(async move {
            for _ in 0..600 {
                if new.sandbox.head().await.is_some() || !new.active() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            if new.sandbox.is_worktree() {
                prev.sandbox.discard().await;
                me.runs.lock().unwrap().retain(|r| r.id != prev.id);
            }
        });
        Ok(run)
    }

    /// Start a run, optionally from a specific commit. Replays (benchmarks)
    /// don't log themselves as tasks or training data.
    pub fn start_run_at(self: &Arc<Self>, task: &str, base: Option<String>, replay: bool) -> Result<Arc<Run>> {
        self.start_run_with(task, base, replay, Default::default(), None)
    }

    /// The full form: pins and checks just for this run.
    pub fn start_run_with(
        self: &Arc<Self>,
        task: &str,
        base: Option<String>,
        replay: bool,
        pins: BTreeMap<String, String>,
        checks: Option<Vec<String>>,
    ) -> Result<Arc<Run>> {
        self.start_run_opts(task, RunOpts { base, replay, pins, checks, ..Default::default() })
    }

    pub fn start_run_opts(self: &Arc<Self>, task: &str, opts: RunOpts) -> Result<Arc<Run>> {
        let RunOpts { base, replay, mut pins, checks, mut mode, review, keep_base, unattended, source, images, mut style, agent, attempts, scope, quiet } = opts;
        let quiet = quiet.unwrap_or_else(|| self.cfg.read().unwrap().quiet);
        // Folders the task may change: checked up front so a typo isn't a silent no-op.
        let scope = crate::folders::normalize(&scope.unwrap_or_else(|| self.cfg.read().unwrap().scope.clone()));
        let missing = crate::folders::missing(&self.cfg.read().unwrap().workspace, &scope);
        if !missing.is_empty() {
            anyhow::bail!("There's no folder called {} in the project. Pick a folder that exists, or leave it empty for the whole project.", missing.join(", "));
        }
        // A custom agent, named or @mentioned at the start of the task.
        let (agent, task_text) = match agent.and_then(|a| crate::agents::get(self, &a)) {
            Some(a) => (Some(a), task.to_string()),
            None => match crate::agents::mention(self, task) {
                Some((a, rest)) => (Some(a), rest),
                None => (None, task.to_string()),
            },
        };
        let task = task_text.as_str();
        if let Some(a) = &agent {
            style = Some("agent".into());
            if let Some(m) = crate::agents::model_for(self, a, "code") {
                pins.entry("code".into()).or_insert(m);
            }
        }
        // Slash commands expand into their template.
        let mut make_kind: Option<String> = None;
        let expanded;
        let mut task = task.trim();
        if task.starts_with('/') && !task.starts_with("//") {
            match crate::hooks::expand(self, task) {
                Some((t, m)) => {
                    expanded = t;
                    task = &expanded;
                    // A making command: one agent step of that kind, no plan, no tests.
                    if let Some(k) = m.strip_prefix("make:") {
                        make_kind = Some(k.to_string());
                        mode = Some("build".into());
                    } else if mode.is_none() {
                        mode = Some(m);
                    }
                }
                None => {
                    let names: Vec<String> = crate::hooks::commands(self).iter().map(|c| format!("/{}", c.name)).collect();
                    bail!("There's no command {}. Try one of: {}.", task.split_whitespace().next().unwrap_or(task), names.join(", "));
                }
            }
        }
        if task.is_empty() {
            bail!("Describe what you want built first.");
        }
        // Pasted images go in the run's folder; the planner is told where, so a
        // vision step reads them and the visual check compares against them.
        let attachments: Vec<(String, Vec<u8>)> = images
            .into_iter()
            .enumerate()
            .map(|(i, (name, bytes))| {
                let ext = std::path::Path::new(&name).extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).filter(|e| ["png", "jpg", "jpeg", "webp", "gif"].contains(&e.as_str())).unwrap_or_else(|| "png".into());
                (format!(".ocadox/attachments/image-{}.{ext}", i + 1), bytes)
            })
            .collect();
        let with_images;
        if !attachments.is_empty() {
            with_images = format!(
                "{task}\n\nI attached {} image(s): {}. They show what I mean (a screenshot, a mockup or an error). Have a vision step look at them, and if this builds a page, list them in that step's files so the result is compared against them.",
                attachments.len(),
                attachments.iter().map(|a| a.0.as_str()).collect::<Vec<_>>().join(", ")
            );
            task = &with_images;
        }
        let checks = if make_kind.is_some() { Some(vec![]) } else { checks };
        // No checks given or configured: use the project's own tests.
        let checks = checks.or_else(|| {
            let c = self.cfg.read().unwrap();
            (c.checker.commands.is_empty() && c.checker.detect).then(|| crate::checks::detect(std::path::Path::new(&c.workspace))).filter(|d| !d.is_empty())
        });
        let has_checks = checks.as_ref().is_some_and(|c| !c.is_empty()) || !self.cfg.read().unwrap().checker.commands.is_empty();
        let id = format!("{}-{:04x}", chrono_like_stamp(), rand::random::<u16>());
        let mut sandbox = Sandbox::new(self.cfg.clone(), self.governor.clone(), self.approvals.clone(), self.bus.clone(), id.clone());
        sandbox.start_at = base;
        // Quiet runs never ask: commands that need approval are skipped.
        sandbox.unattended = replay || unattended || quiet;
        sandbox.keep_base = keep_base;
        sandbox.checks = checks.clone().unwrap_or_default();
        let mut run = Run::new(id.clone(), task.to_string(), sandbox, self.bus.clone(), replay);
        run.pins = pins;
        run.checks = checks;
        run.mode = if mode.as_deref() == Some("ask") { "ask".into() } else { "build".into() };
        run.review = review && !replay && !unattended && !quiet && run.mode == "build";
        run.quiet = quiet;
        // Checking the plan first only makes sense when there is a plan.
        run.kind_hint = make_kind.clone();
        run.style = if make_kind.is_some() { "agent".into() } else if run.review { "steps".into() } else { style.filter(|s| s == "agent" || s == "steps").unwrap_or_else(|| self.cfg.read().unwrap().default_style.clone()) };
        run.source = source;
        run.attachments = attachments;
        run.agent = agent.as_ref().map(|a| a.name.clone());
        run.scope = scope;
        // The default extra attempts need checks to choose between them; an
        // explicit number is used as given (a judge picks when there are no checks).
        run.attempts = attempts.unwrap_or_else(|| if has_checks { self.cfg.read().unwrap().attempts } else { 1 }).clamp(1, 10);
        let run = Arc::new(run);
        self.runs.lock().unwrap().push(run.clone());
        self.bus.emit(json!({"type": "run", "runId": id, "state": "planning", "task": task, "replay": replay, "mode": run.mode, "style": run.style, "source": run.source, "scope": run.scope, "quiet": run.quiet}));
        tokio::spawn(crate::orchestrator::execute(self.clone(), run.clone()));
        Ok(run)
    }

    /// Lines worth a second look, per file, using each model's learned threshold.
    pub fn flagged(&self, run: &Run) -> Value {
        let default = self.cfg.read().unwrap().doubt.threshold;
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for d in run.doubts.lock().unwrap().iter() {
            let model = d["model"].as_str().unwrap_or("");
            let t = self.calibration.threshold(model, default);
            let path = d["path"].as_str().unwrap_or("").to_string();
            for l in d["lines"].as_array().into_iter().flatten() {
                let (Some(text), Some(p)) = (l[0].as_str(), l[1].as_f64()) else { continue };
                if p < t && !text.trim().is_empty() {
                    out.entry(path.clone()).or_default().push(text.to_string());
                }
            }
        }
        json!(out)
    }

    /// Claim the single slot for a long background job.
    pub fn begin_job(&self, name: &str) -> Result<()> {
        let mut j = self.job.lock().unwrap();
        if let Some(cur) = &*j {
            bail!("A {cur} is already running. Wait for it to finish.");
        }
        *j = Some(name.to_string());
        Ok(())
    }

    /// Record an outcome for every finished step of a run.
    fn outcome_for_steps(&self, run: &Run, kind: &str) {
        if run.is_replay {
            return;
        }
        for s in run.board.lock().unwrap().steps.iter().filter(|s| s.status == "done") {
            if let Some(m) = &s.model {
                self.ledger.outcome(&run.id, &s.id, m, &s.kind, kind);
            }
        }
    }

    pub fn state(&self) -> Value {
        let cfg = self.cfg.read().unwrap().clone();
        let budget = self.scheduler.budget();
        let resident = self.scheduler.resident();
        let avail = self.availability.read().unwrap().clone();
        let models: Vec<Value> = cfg
            .models
            .iter()
            .map(|m| {
                let est = vram::estimate(m, None);
                json!({
                    "id": m.id, "model": m.model, "backend": m.backend, "ctx": m.ctx,
                    "skills": m.skills, "tok_s": m.tok_s, "vision": m.vision,
                    "resident_pref": m.resident,
                    "adapters": m.adapters.iter().map(|a| a.name.clone()).collect::<Vec<_>>(),
                    "vram": est, "fits": est.total <= budget,
                    "max_ctx": vram::max_context(m, budget),
                    "loaded": resident.contains_key(&m.id),
                    "enabled": m.enabled,
                    "availability": if !cfg.runnable(&m.id) { "no backend".to_string() } else { avail.get(&m.id).cloned().unwrap_or_else(|| if m.enabled { "unknown".into() } else { "disabled".into() }) },
                    "backend_kind": cfg.backends.iter().find(|b| b.id == m.backend).map(|b| b.kind.clone()),
                    "machine": cfg.backends.iter().find(|b| b.id == m.backend).and_then(|b| b.machine.clone()),
                    "adapter": resident.get(&m.id).and_then(|r| r.adapter.clone()),
                    "history": self.history.for_model(&m.id),
                    "scores": self.router.scores_for(m, &cfg.models, &cfg.routing),
                    "on_cpu": self.on_cpu.read().unwrap().get(&m.id),
                })
            })
            .collect();
        let pending: Vec<Value> = self
            .approvals
            .pending
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p)| p.decided.is_none())
            .map(|(id, p)| json!({"id": id, "runId": p.run, "command": p.command}))
            .collect();
        json!({
            "workspace": cfg.workspace,
            "corner_chat": cfg.corner_chat,
            "demo": self.demo,
            "models": models,
            "pins": cfg.pins,
            "routing": cfg.routing,
            "warnings": cfg.warnings,
            "governor": self.governor.state(),
            "sandbox": cfg.sandbox,
            "checker": cfg.checker,
            "hw": self.monitor.last(),
            "vram": {"used": (self.scheduler.used() * 100.0).round() / 100.0, "budget": budget},
            "runs": self.runs.lock().unwrap().iter().filter(|r| !r.is_replay).map(|r| r.summary()).collect::<Vec<_>>(),
            "pending": pending,
            "mcp": self.mcp_clients().iter().map(|c| json!({"name": c.name, "tools": c.tools().len()})).collect::<Vec<_>>(),
            "job": *self.job.lock().unwrap(),
            "tournament": cfg.tournament,
            "parallel_runs": cfg.parallel_runs,
            "offline": cfg.offline,
            "machines": cfg.machines.len(),
            "setup_needed": !self.demo && (cfg.models.is_empty() || !cfg.path.as_ref().map(|p| p.is_file()).unwrap_or(false)),
            "night": cfg.night,
            "replayable_tasks": crate::bench::tasks(self, 1000).len(),
        })
    }

    fn set_governor(self: &Arc<Self>, mut patch: Value) -> Value {
        const ALLOWED: [&str; 8] = ["vram_budget_gb", "gpu_power_limit_w", "temp_limit_c", "cpu_quota_pct", "ram_max_gb", "max_concurrency", "pause_when_running", "paused"];
        if let Some(o) = patch.as_object_mut() {
            o.retain(|k, _| ALLOWED.contains(&k.as_str()));
        }
        self.governor.update(&patch);
        let mut save = patch.clone();
        if let Some(o) = save.as_object_mut() {
            o.remove("paused");
            if !o.is_empty() {
                let limits = serde_json::to_value(&*self.governor.limits.lock().unwrap()).unwrap_or_default();
                self.cfg.write().unwrap().governor = self.governor.limits.lock().unwrap().clone();
                self.cfg.read().unwrap().persist(|raw| raw["governor"] = limits);
            }
        }
        self.governor.state()
    }

    fn pin(&self, skill: &str, model: Option<&str>) -> Result<Value> {
        if !SKILLS.contains(&skill) {
            bail!("Unknown skill {skill}.");
        }
        {
            let mut c = self.cfg.write().unwrap();
            match model.filter(|m| !m.is_empty()) {
                Some(m) => {
                    c.model(m)?;
                    c.pins.insert(skill.into(), m.into());
                }
                None => {
                    c.pins.remove(skill);
                }
            }
        }
        let c = self.cfg.read().unwrap();
        let pins: BTreeMap<String, String> = c.pins.clone();
        let pv = json!(pins);
        c.persist(|raw| raw["pins"] = pv);
        Ok(json!({"pins": pins}))
    }

    fn set_routing(&self, mode: &str) -> Result<Value> {
        if !["rules", "scores", "learned"].contains(&mode) {
            bail!("Unknown routing mode {mode}.");
        }
        self.cfg.write().unwrap().routing = mode.into();
        self.cfg.read().unwrap().persist(|raw| raw["routing"] = json!(mode));
        Ok(json!({"routing": mode}))
    }
}

/// HHMMSS in local-ish time without pulling in a date crate (UTC is fine for ids).
fn chrono_like_stamp() -> String {
    let s = crate::now_secs() as u64 % 86_400;
    format!("{:02}{:02}{:02}", s / 3600, (s / 60) % 60, s % 60)
}

fn cfg_state_dir_slots(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("slots.txt")
}

impl Engine {
    /// The cache file name for a model and a system prompt: same model + same
    /// project outline = same file.
    pub fn slot_name(model: &ModelSpec, system: &str) -> String {
        // FNV-1a, enough to tell prompts apart.
        let mut h: u64 = 0xcbf29ce484222325;
        for b in system.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        let safe: String = model.id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
        format!("ocadox-{safe}-{h:016x}.bin")
    }

    /// Before a model's first request in a step: restore its saved prompt cache if we have one.
    pub async fn slot_restore(&self, model: &ModelSpec, system: &str, run_id: &str) -> bool {
        if !model.slot_cache {
            return false;
        }
        let name = Self::slot_name(model, system);
        if !self.slots.lock().unwrap().contains(&name) {
            return false;
        }
        match self.scheduler.backend_for(model).slot(model, "restore", &name).await {
            Ok(()) => {
                self.bus.emit(json!({"type": "cache", "runId": run_id, "model": model.id, "action": "restored", "file": name}));
                true
            }
            Err(e) => {
                self.bus.log("warn", e.to_string());
                self.slots.lock().unwrap().remove(&name);
                false
            }
        }
    }

    /// After a model processed a new project outline: save it for next time.
    pub async fn slot_save(&self, model: &ModelSpec, system: &str, run_id: &str) {
        if !model.slot_cache {
            return;
        }
        let name = Self::slot_name(model, system);
        if self.slots.lock().unwrap().contains(&name) {
            return;
        }
        match self.scheduler.backend_for(model).slot(model, "save", &name).await {
            Ok(()) => {
                let mut s = self.slots.lock().unwrap();
                s.insert(name.clone());
                let _ = std::fs::write(cfg_state_dir_slots(&self.cfg.read().unwrap().state_dir()), s.iter().cloned().collect::<Vec<_>>().join("\n"));
                drop(s);
                self.bus.emit(json!({"type": "cache", "runId": run_id, "model": model.id, "action": "saved", "file": name}));
            }
            Err(e) => self.bus.log("warn", e.to_string()),
        }
    }
}

impl Engine {
    /// Add a model to the live lineup (not saved to the config file).
    pub fn add_model(&self, m: ModelSpec) {
        let mut c = self.cfg.write().unwrap();
        c.models.retain(|x| x.id != m.id);
        c.models.push(m);
    }

    pub fn remove_model(&self, id: &str) {
        self.cfg.write().unwrap().models.retain(|x| x.id != id);
        self.availability.write().unwrap().remove(id);
    }

    /// Save a model into ocadox.config.json (replacing one with the same id).
    /// Phone access: None asks, Some(true) turns it on, Some(false) off.
    pub async fn phone_access(self: &Arc<Self>, want: Option<bool>) -> Result<Value> {
        let cur = self.phone.lock().unwrap().as_ref().map(|p| p.0.clone());
        let status = |url: Option<String>| {
            #[cfg(feature = "server")]
            let qr = url.as_deref().map(crate::server::qr_svg);
            #[cfg(not(feature = "server"))]
            let qr: Option<String> = None;
            // The Tailscale address on its own, for using it away from home.
            #[cfg(feature = "server")]
            let away = url.as_deref().and_then(|u| {
                let port = u.split("://").nth(1)?.split('/').next()?.rsplit(':').next()?.to_string();
                let token = u.split("t=").nth(1)?.split('&').next()?.to_string();
                crate::server::tailscale_ip().map(|a| format!("http://{a}:{port}/?t={token}"))
            });
            #[cfg(not(feature = "server"))]
            let away: Option<String> = None;
            json!({"on": url.is_some(), "url": url, "qr": qr, "away": away})
        };
        match want {
            None => Ok(status(cur)),
            Some(false) => {
                if let Some((_, h)) = self.phone.lock().unwrap().take() {
                    h.abort();
                }
                Ok(status(None))
            }
            Some(true) => {
                if cur.is_some() {
                    return Ok(status(cur));
                }
                #[cfg(feature = "server")]
                {
                    let port = std::env::var("OCADOX_PHONE_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(7879);
                    let (url, h) = crate::server::start_lan(self.clone(), port).await?;
                    *self.phone.lock().unwrap() = Some((url.clone(), h));
                    Ok(status(Some(url)))
                }
                #[cfg(not(feature = "server"))]
                bail!("This build of Ocadox has no web server. Use `ocadox serve --lan`.")
            }
        }
    }

    /// Take a new config (from the setup wizard) without restarting.
    pub fn reload(&self, new: Config) {
        self.offline.store(new.offline, Ordering::SeqCst);
        let backends: HashMap<String, Arc<Backend>> = new.backends.iter().map(|b| (b.id.clone(), Arc::new(Backend::new(b, self.offline.clone())))).collect();
        self.scheduler.set_backends(backends);
        *self.cfg.write().unwrap() = new;
        self.bus.emit(json!({"type": "config", "state": "reloaded"}));
    }

    pub fn persist_model(&self, m: &ModelSpec) {
        let v = serde_json::to_value(m).unwrap_or_default();
        self.cfg.read().unwrap().persist(|raw| {
            if let Some(arr) = raw["models"].as_array_mut() {
                arr.retain(|x| x["id"] != m.id.as_str());
                arr.push(v);
            }
        });
    }
}

/// Folders from the app: a list, or one string ("src/ui, docs").
fn scope_arg(v: &Value) -> Option<Vec<String>> {
    match v {
        Value::Array(a) => Some(a.iter().filter_map(|x| x.as_str().map(String::from)).collect()),
        Value::String(s) if !s.trim().is_empty() => Some(vec![s.clone()]),
        _ => None,
    }
}

/// From Ollama's /api/ps: (model id, share on the CPU) for loaded models with
/// more than 2% outside the GPU.
fn spilled<'a>(ps: &Value, models: impl Iterator<Item = &'a crate::config::ModelSpec>) -> Vec<(String, f64)> {
    let models: Vec<&crate::config::ModelSpec> = models.collect();
    let bare = |n: &str| n.strip_suffix(":latest").unwrap_or(n).to_string();
    let mut out = vec![];
    for e in ps["models"].as_array().into_iter().flatten() {
        let (size, vram) = (e["size"].as_f64().unwrap_or(0.0), e["size_vram"].as_f64().unwrap_or(0.0));
        if size <= 0.0 {
            continue;
        }
        let share = 1.0 - vram / size;
        if share <= 0.02 {
            continue;
        }
        let names = [bare(e["name"].as_str().unwrap_or("")), bare(e["model"].as_str().unwrap_or(""))];
        if let Some(m) = models.iter().find(|m| names.contains(&bare(&m.model))) {
            out.push((m.id.clone(), (share * 100.0).round() / 100.0));
        }
    }
    out
}

#[cfg(test)]
mod spill_tests {
    #[test]
    fn finds_models_running_partly_on_the_cpu() {
        let m = |id: &str, model: &str| -> crate::config::ModelSpec { serde_json::from_value(serde_json::json!({"id": id, "backend": "ollama", "model": model})).unwrap() };
        let models = [m("big", "qwen3.6:27b"), m("small", "lfm3:1.7b")];
        let ps = serde_json::json!({"models": [
            {"name": "qwen3.6:27b", "size": 22_000_000_000u64, "size_vram": 18_700_000_000u64},
            {"name": "lfm3:1.7b", "size": 2_000_000_000u64, "size_vram": 2_000_000_000u64}
        ]});
        assert_eq!(super::spilled(&ps, models.iter()), vec![("big".to_string(), 0.15)]);
    }
}
