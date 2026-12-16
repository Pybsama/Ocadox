//! Decides what lives in VRAM.
//!
//!  - Models marked `resident` are loaded at start and never evicted.
//!  - Other models load on demand. When the budget is full, the least recently
//!    used model that isn't busy is unloaded first.
//!  - Models with LoRA adapters switch adapters instead of reloading.

use crate::backends::Backend;
use crate::config::ModelSpec;
use crate::engine::SharedCfg;
use crate::events::Bus;
use crate::hw::{vram, Governor};
use crate::wait_until;
use anyhow::{bail, Result};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct Resident {
    pub gb: f64,
    pub last: Instant,
    pub busy: u32,
    pub adapter: Option<String>,
}

#[derive(Default)]
struct State {
    resident: HashMap<String, Resident>,
    loading: HashSet<String>,
}

pub struct Scheduler {
    cfg: SharedCfg,
    backends: std::sync::RwLock<HashMap<String, Arc<Backend>>>,
    gov: Arc<Governor>,
    bus: Bus,
    state: Mutex<State>,
}

impl Scheduler {
    pub fn new(cfg: SharedCfg, backends: HashMap<String, Arc<Backend>>, gov: Arc<Governor>, bus: Bus) -> Self {
        Self { cfg, backends: std::sync::RwLock::new(backends), gov, bus, state: Mutex::new(State::default()) }
    }

    /// This machine's VRAM budget.
    pub fn budget(&self) -> f64 {
        self.gov.budget()
    }

    /// Which machine a model runs on: its backend's `machine`, or "local".
    pub fn machine_of(&self, id: &str) -> String {
        let cfg = self.cfg.read().unwrap();
        cfg.model(id).ok().and_then(|m| cfg.backends.iter().find(|b| b.id == m.backend)).and_then(|b| b.machine.clone()).unwrap_or_else(|| "local".into())
    }

    /// The budget on a machine: the governor's here, 95% of the configured memory elsewhere.
    pub fn budget_on(&self, machine: &str) -> f64 {
        if machine == "local" {
            return self.budget();
        }
        self.cfg.read().unwrap().machines.iter().find(|m| m.id == machine).map(|m| m.vram_gb * 0.95).unwrap_or(0.0)
    }

    /// How fast a model's machine is next to this one (1.0 for this one).
    pub fn speed_of(&self, id: &str) -> f64 {
        let machine = self.machine_of(id);
        self.cfg.read().unwrap().machines.iter().find(|m| m.id == machine).and_then(|m| m.speed).unwrap_or(1.0).clamp(0.01, 1.0)
    }

    /// Is a full-speed machine free right now (nothing it has loaded is
    /// working)? Then a slower machine should wait its turn.
    pub fn fast_machine_free(&self) -> bool {
        let busy: Vec<String> = self.state.lock().unwrap().resident.iter().filter(|(_, r)| r.busy > 0).map(|(k, _)| k.clone()).collect();
        let busy_machines: std::collections::HashSet<String> = busy.iter().map(|k| self.machine_of(k)).collect();
        let cfg = self.cfg.read().unwrap();
        let fast = std::iter::once("local".to_string()).chain(cfg.machines.iter().filter(|m| m.speed.unwrap_or(1.0) >= 0.99).map(|m| m.id.clone()));
        fast.into_iter().any(|m| !busy_machines.contains(&m))
    }

    pub fn budget_for(&self, id: &str) -> f64 {
        self.budget_on(&self.machine_of(id))
    }

    /// VRAM in use on this machine.
    pub fn used(&self) -> f64 {
        self.used_on("local")
    }

    pub fn used_on(&self, machine: &str) -> f64 {
        let ids: Vec<(String, f64)> = self.state.lock().unwrap().resident.iter().map(|(k, r)| (k.clone(), r.gb)).collect();
        ids.into_iter().filter(|(k, _)| self.machine_of(k) == machine).map(|(_, g)| g).sum()
    }

    pub fn is_resident(&self, id: &str) -> bool {
        self.state.lock().unwrap().resident.contains_key(id)
    }

    pub fn resident(&self) -> HashMap<String, Resident> {
        self.state.lock().unwrap().resident.clone()
    }

    fn model(&self, id: &str) -> Result<ModelSpec> {
        Ok(self.cfg.read().unwrap().model(id)?.clone())
    }

    /// The backend that serves embeddings: the named one, else the first real one, else the demo one.
    pub fn embed_backend(&self, id: Option<&str>) -> Option<Arc<Backend>> {
        if let Some(id) = id {
            return self.backends.read().unwrap().get(id).cloned();
        }
        let cfg = self.cfg.read().unwrap();
        // With this computer's GPU off, embeddings run on another machine too.
        let elsewhere = if cfg.local_gpu { None } else { cfg.backends.iter().find(|b| b.kind != "mock" && b.machine.is_some()) };
        elsewhere.or_else(|| cfg.backends.iter().find(|b| b.kind != "mock")).or_else(|| cfg.backends.first()).and_then(|b| self.backends.read().unwrap().get(&b.id).cloned())
    }

    pub fn backend_for(&self, m: &ModelSpec) -> Arc<Backend> {
        self.backends.read().unwrap()[&m.backend].clone()
    }

    /// Load the always-resident models that `usable` allows.
    pub fn warm_residents(self: &Arc<Self>, usable: impl Fn(&str) -> bool) {
        let ids: Vec<String> = self.cfg.read().unwrap().models.iter().filter(|m| m.resident && usable(&m.id)).map(|m| m.id.clone()).collect();
        for id in ids {
            let me = self.clone();
            tokio::spawn(async move {
                match me.acquire(&id, None).await {
                    Ok(()) => me.release(&id),
                    Err(e) => me.bus.log("error", e.to_string()),
                }
            });
        }
    }

    fn is_pinned(&self, id: &str) -> bool {
        self.cfg.read().unwrap().model(id).map(|m| m.resident).unwrap_or(false)
    }

    /// Backend ids and kinds in use, for health checks.
    /// Swap in a new set of backends (after the setup wizard rewrites the config).
    pub fn set_backends(&self, b: HashMap<String, Arc<Backend>>) {
        *self.backends.write().unwrap() = b;
    }

    pub fn backends(&self) -> Vec<(String, Arc<Backend>)> {
        self.backends.read().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    fn freeable(&self, machine: &str) -> f64 {
        let list: Vec<(String, u32, f64)> = self.state.lock().unwrap().resident.iter().map(|(id, r)| (id.clone(), r.busy, r.gb)).collect();
        list.into_iter().filter(|(id, busy, _)| *busy == 0 && !self.is_pinned(id) && self.machine_of(id) == machine).map(|x| x.2).sum()
    }

    /// Make sure a model (and optionally one of its adapters) is loaded, and mark it busy.
    pub async fn acquire(&self, id: &str, adapter: Option<&str>) -> Result<()> {
        let model = self.model(id)?;
        wait_until(|| !self.state.lock().unwrap().loading.contains(id)).await;

        if !self.is_resident(id) {
            let need = vram::estimate(&model, None).total;
            let machine = self.machine_of(id);
            let budget = self.budget_on(&machine);
            if need > budget {
                bail!("{id} needs about {need:.1} GB but the VRAM budget{} is {budget:.1} GB. Lower its context or quantization, or raise the budget.", if machine == "local" { String::new() } else { format!(" on {machine}") });
            }
            let pinned: f64 = {
                let ids: Vec<(String, f64)> = self.state.lock().unwrap().resident.iter().map(|(k, r)| (k.clone(), r.gb)).collect();
                ids.into_iter().filter(|(rid, _)| self.is_pinned(rid) && self.machine_of(rid) == machine).map(|(_, g)| g).sum()
            };
            if need > budget - pinned {
                bail!(
                    "{id} needs about {need:.1} GB, but only {:.1} GB is left after the always-loaded models. Lower its context, use a smaller quant, or keep fewer models resident.",
                    budget - pinned
                );
            }
            // Wait until enough can be freed (busy models can't be evicted).
            wait_until(|| self.freeable(&machine) + (self.budget_on(&machine) - self.used_on(&machine)) >= need).await;
            self.evict_for(&machine, need).await;

            self.state.lock().unwrap().loading.insert(id.to_string());
            self.bus.emit(json!({"type": "model", "id": id, "state": "loading", "gb": need}));
            let r = self.backend_for(&model).load(&model).await;
            self.state.lock().unwrap().loading.remove(id);
            r?;
            self.state.lock().unwrap().resident.insert(id.to_string(), Resident { gb: need, last: Instant::now(), busy: 0, adapter: None });
            self.bus.emit(json!({"type": "model", "id": id, "state": "resident", "gb": need}));
        }

        let current_adapter = {
            let mut st = self.state.lock().unwrap();
            let r = st.resident.get_mut(id).unwrap();
            r.busy += 1;
            r.last = Instant::now();
            r.adapter.clone()
        };
        let want = adapter.map(String::from);
        if want != current_adapter && !model.adapters.is_empty() {
            let scales: Vec<(u32, f64)> = model.adapters.iter().map(|a| (a.index, if Some(&a.name) == want.as_ref() { 1.0 } else { 0.0 })).collect();
            self.backend_for(&model).set_adapters(&model, &scales).await?;
            if let Some(r) = self.state.lock().unwrap().resident.get_mut(id) {
                r.adapter = want.clone();
            }
            self.bus.emit(json!({"type": "model", "id": id, "state": "adapter", "detail": want.unwrap_or_else(|| "base".into())}));
        }
        Ok(())
    }

    pub fn release(&self, id: &str) {
        if let Some(r) = self.state.lock().unwrap().resident.get_mut(id) {
            r.busy = r.busy.saturating_sub(1);
            r.last = Instant::now();
        }
    }

    pub async fn unload(&self, id: &str) -> Result<()> {
        {
            let mut st = self.state.lock().unwrap();
            match st.resident.get(id) {
                Some(r) if r.busy == 0 => {
                    st.resident.remove(id);
                }
                _ => return Ok(()),
            }
        }
        let model = self.model(id)?;
        self.backend_for(&model).unload(&model).await?;
        self.bus.emit(json!({"type": "model", "id": id, "state": "unloaded"}));
        Ok(())
    }

    /// Seconds-ish cost of getting a model ready. Zero if already loaded.
    pub fn swap_cost(&self, id: &str) -> f64 {
        if self.is_resident(id) {
            return 0.0;
        }
        match self.model(id) {
            Ok(m) => 1.0 + vram::estimate(&m, None).weights / 3.0,
            Err(_) => 99.0,
        }
    }

    async fn evict_for(&self, machine: &str, need: f64) {
        let mut victims: Vec<(String, Instant)> = {
            let list: Vec<(String, u32, Instant)> = self.state.lock().unwrap().resident.iter().map(|(id, r)| (id.clone(), r.busy, r.last)).collect();
            list.into_iter().filter(|(id, busy, _)| *busy == 0 && !self.is_pinned(id) && self.machine_of(id) == machine).map(|(id, _, l)| (id, l)).collect()
        };
        victims.sort_by_key(|v| v.1);
        for (id, _) in victims {
            if self.budget_on(machine) - self.used_on(machine) >= need {
                return;
            }
            let _ = self.unload(&id).await;
        }
    }
}
