//! Wires everything together and exposes the API that the desktop window,
//! the browser UI and the CLI all use: [`Engine::call`] takes a method name and
//! JSON arguments and returns JSON, so it crosses into JavaScript as-is.

use crate::backends::{Backend, ChatOpts, ChatResult};
use crate::board::Board;
use crate::config::{Config, ModelSpec, SKILLS};
use crate::events::Bus;
use crate::history::History;
use crate::hw::{vram, Governor, Monitor};
use crate::mcp::McpClient;
use crate::router::Router;
use crate::run::Run;
use crate::sandbox::{Approvals, Sandbox};
use crate::scheduler::Scheduler;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};

pub type SharedCfg = Arc<RwLock<Config>>;
/// Model id -> "ready" | "missing" | "offline" | "disabled". No entry means not checked yet.
pub type Availability = Arc<RwLock<HashMap<String, String>>>;

/// Names of API methods the UI may call.
pub const API: [&str; 16] = [
    "state", "startRun", "stopRun", "approve", "setGovernor", "pin", "setRouting", "preview", "diff", "undo", "merge", "discard", "loadModel", "unloadModel", "recheck", "setEnabled",
];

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
    pub governor: Arc<Governor>,
    pub scheduler: Arc<Scheduler>,
    pub router: Router,
    pub history: Arc<History>,
    pub approvals: Arc<Approvals>,
    pub availability: Availability,
    pub runs: Mutex<Vec<Arc<Run>>>,
    mcp: Mutex<Vec<Arc<McpClient>>>,
}

impl Engine {
    pub fn new(cfg: Config, demo: bool) -> Arc<Self> {
        let bus = Bus::new();
        let backends: HashMap<String, Arc<Backend>> = cfg.backends.iter().map(|b| (b.id.clone(), Arc::new(Backend::new(b)))).collect();
        let monitor = Arc::new(Monitor::new(cfg.governor.pause_when_running.clone(), demo));
        let governor = Arc::new(Governor::new(cfg.governor.clone(), monitor.clone(), bus.clone()));
        let history = Arc::new(History::new(cfg.state_dir()));
        let cfg: SharedCfg = Arc::new(RwLock::new(cfg));
        let scheduler = Arc::new(Scheduler::new(cfg.clone(), backends, governor.clone(), bus.clone()));
        let availability: Availability = Arc::new(RwLock::new(HashMap::new()));
        let router = Router::new(cfg.clone(), scheduler.clone(), history.clone(), availability.clone());
        Arc::new(Self {
            availability,
            approvals: Arc::new(Approvals::new(bus.clone())),
            cfg,
            bus,
            demo,
            monitor,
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
        self.monitor.start(self.bus.clone());
        self.governor.start();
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
        for spec in specs {
            let me = self.clone();
            let ws = ws.clone();
            tokio::spawn(async move {
                match McpClient::start(&spec, &ws).await {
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
        let mut next = HashMap::new();
        for m in &models {
            let s = if !m.enabled {
                "disabled"
            } else {
                match listed.get(&m.backend) {
                    Some(Ok(v)) if has_model(v, &m.model) => "ready",
                    Some(Ok(_)) => "missing",
                    _ => "offline",
                }
            };
            next.insert(m.id.clone(), s.to_string());
        }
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
        let bus = self.bus.clone();
        let (run_id, step_id, mid) = (run_id.to_string(), step_id.to_string(), model.id.clone());
        let on_token = Arc::new(move |t: &str| {
            bus.emit(json!({"type": "token", "runId": run_id, "stepId": step_id, "model": mid, "text": t}));
        });
        self.chat(model, messages, ChatOpts { schema, on_token: Some(on_token), ..Default::default() }).await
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
                    json!({"role": "system", "content": "[[lobe:compact]] Summarize this agent transcript in under 150 words. Keep file names, decisions, errors and what is left to do."}),
                    json!({"role": "user", "content": text}),
                ],
                ChatOpts { max_tokens: Some(400), ..Default::default() },
            )
            .await;
        self.scheduler.release(&route.model);
        Ok(r?.text.trim().to_string())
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
            "startRun" => self.start_run(&s(0)),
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
            "preview" => Ok(serde_json::to_value(self.router.route(&s(0))?)?),
            "diff" => Ok(json!({"diff": self.run(&s(0))?.sandbox.diff().await})),
            "undo" => {
                let r = self.run(&s(0))?;
                let ok = r.sandbox.undo().await;
                Ok(json!({"ok": ok, "diff": r.sandbox.diff().await}))
            }
            "merge" => {
                let r = self.run(&s(0))?;
                let (ok, message) = r.sandbox.merge().await;
                if ok {
                    *r.state.lock().unwrap() = "merged".into();
                    self.bus.emit(json!({"type": "run", "runId": r.id, "state": "merged", "detail": message}));
                }
                Ok(json!({"ok": ok, "message": message}))
            }
            "discard" => {
                let r = self.run(&s(0))?;
                r.sandbox.discard().await;
                *r.state.lock().unwrap() = "discarded".into();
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
        let task = task.trim();
        if task.is_empty() {
            bail!("Describe what you want built first.");
        }
        let id = format!("{}-{:04x}", chrono_like_stamp(), rand::random::<u16>());
        let sandbox = Sandbox::new(self.cfg.clone(), self.governor.clone(), self.approvals.clone(), self.bus.clone(), id.clone());
        let run = Arc::new(Run {
            id: id.clone(),
            task: task.to_string(),
            sandbox,
            board: Mutex::new(Board::new(id.clone(), task.to_string(), self.bus.clone())),
            state: Mutex::new("planning".into()),
            error: Mutex::new(None),
            stop: AtomicBool::new(false),
            attempt: AtomicU32::new(0),
            planner: Mutex::new(None),
            started: crate::now_secs(),
        });
        self.runs.lock().unwrap().push(run.clone());
        self.bus.emit(json!({"type": "run", "runId": id, "state": "planning", "task": task}));
        tokio::spawn(crate::orchestrator::execute(self.clone(), run));
        Ok(json!({"runId": id}))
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
                    "availability": avail.get(&m.id).cloned().unwrap_or_else(|| if m.enabled { "unknown".into() } else { "disabled".into() }),
                    "backend_kind": cfg.backends.iter().find(|b| b.id == m.backend).map(|b| b.kind.clone()),
                    "adapter": resident.get(&m.id).and_then(|r| r.adapter.clone()),
                    "history": self.history.for_model(&m.id),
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
            "demo": self.demo,
            "models": models,
            "pins": cfg.pins,
            "routing": cfg.routing,
            "governor": self.governor.state(),
            "sandbox": cfg.sandbox,
            "checker": cfg.checker,
            "hw": self.monitor.last(),
            "vram": {"used": (self.scheduler.used() * 100.0).round() / 100.0, "budget": budget},
            "runs": self.runs.lock().unwrap().iter().map(|r| r.summary()).collect::<Vec<_>>(),
            "pending": pending,
            "mcp": self.mcp_clients().iter().map(|c| json!({"name": c.name, "tools": c.tools().len()})).collect::<Vec<_>>(),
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
