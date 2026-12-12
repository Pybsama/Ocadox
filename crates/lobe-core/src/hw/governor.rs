//! Hardware limits.
//!
//!  - VRAM budget: the scheduler never loads past it.
//!  - GPU power cap: nvidia-smi -pl (needs root or a sudoers rule).
//!  - Temperature limit: new model work waits while the GPU is too hot.
//!  - Pause when running: new model work waits while a game or renderer runs.
//!  - Manual pause.
//!  - Concurrency: how many model requests run at once.
//!  - CPU and RAM caps for agent commands, through a systemd user scope (cgroups v2).

use super::Monitor;
use crate::config::GovernorLimits;
use crate::events::Bus;
use crate::{proc, wait_until};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Governor {
    pub limits: Mutex<GovernorLimits>,
    pub manual: Mutex<bool>,
    pub reasons: Mutex<Vec<String>>,
    in_flight: AtomicUsize,
    monitor: Arc<Monitor>,
    bus: Bus,
}

impl Governor {
    pub fn new(limits: GovernorLimits, monitor: Arc<Monitor>, bus: Bus) -> Self {
        Self { limits: Mutex::new(limits), manual: Mutex::new(false), reasons: Mutex::new(vec![]), in_flight: AtomicUsize::new(0), monitor, bus }
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                me.evaluate();
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        if let Some(w) = self.limits.lock().unwrap().gpu_power_limit_w {
            let me = self.clone();
            tokio::spawn(async move { me.apply_power_limit(w).await });
        }
    }

    pub fn budget(&self) -> f64 {
        self.limits.lock().unwrap().vram_budget_gb
    }

    pub fn paused(&self) -> bool {
        !self.reasons.lock().unwrap().is_empty()
    }

    /// Apply a patch from the UI. Returns the keys that should be saved to the config.
    pub fn update(self: &Arc<Self>, patch: &Value) {
        if let Some(p) = patch.get("paused").and_then(Value::as_bool) {
            *self.manual.lock().unwrap() = p;
        }
        let before = self.limits.lock().unwrap().gpu_power_limit_w;
        {
            let mut l = self.limits.lock().unwrap();
            let num = |k: &str| patch.get(k).map(|v| v.as_f64());
            if let Some(Some(v)) = num("vram_budget_gb") {
                l.vram_budget_gb = v;
            }
            if let Some(v) = num("gpu_power_limit_w") {
                l.gpu_power_limit_w = v.filter(|x| *x > 0.0);
            }
            if let Some(v) = num("temp_limit_c") {
                l.temp_limit_c = v;
            }
            if let Some(v) = num("cpu_quota_pct") {
                l.cpu_quota_pct = v.filter(|x| *x > 0.0);
            }
            if let Some(v) = num("ram_max_gb") {
                l.ram_max_gb = v.filter(|x| *x > 0.0);
            }
            if let Some(Some(v)) = num("max_concurrency") {
                l.max_concurrency = (v as usize).max(1);
            }
            if let Some(arr) = patch.get("pause_when_running").and_then(Value::as_array) {
                l.pause_when_running = arr.iter().filter_map(|x| x.as_str().map(String::from)).collect();
                self.monitor.set_watch(l.pause_when_running.clone());
            }
        }
        let after = self.limits.lock().unwrap().gpu_power_limit_w;
        if after != before {
            if let Some(w) = after {
                let me = self.clone();
                tokio::spawn(async move { me.apply_power_limit(w).await });
            }
        }
        self.evaluate();
    }

    /// Wait until model work is allowed, then take a concurrency slot.
    pub async fn acquire(&self) {
        loop {
            wait_until(|| !self.paused() && self.in_flight.load(Ordering::SeqCst) < self.limits.lock().unwrap().max_concurrency.max(1)).await;
            let max = self.limits.lock().unwrap().max_concurrency.max(1);
            let cur = self.in_flight.load(Ordering::SeqCst);
            if cur < max && self.in_flight.compare_exchange(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return;
            }
        }
    }

    pub fn release(&self) {
        let mut cur = self.in_flight.load(Ordering::SeqCst);
        while cur > 0 {
            match self.in_flight.compare_exchange(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Wrap an agent command so it runs under CPU and memory caps.
    pub fn wrap(&self, argv: Vec<String>) -> Vec<String> {
        let l = self.limits.lock().unwrap();
        let mut props: Vec<String> = vec![];
        if let Some(c) = l.cpu_quota_pct {
            props.extend(["-p".into(), format!("CPUQuota={}%", c as u64)]);
        }
        if let Some(r) = l.ram_max_gb {
            props.extend(["-p".into(), format!("MemoryMax={r}G")]);
        }
        if props.is_empty() || proc::which("systemd-run").is_none() {
            return argv;
        }
        let mut out: Vec<String> = ["systemd-run", "--user", "--scope", "--quiet", "--collect"].map(String::from).to_vec();
        out.extend(props);
        out.push("--".into());
        out.extend(argv);
        out
    }

    pub fn state(&self) -> Value {
        json!({
            "limits": *self.limits.lock().unwrap(),
            "paused": self.paused(),
            "reasons": *self.reasons.lock().unwrap(),
            "manual": *self.manual.lock().unwrap(),
        })
    }

    fn evaluate(&self) {
        let mut reasons = vec![];
        if *self.manual.lock().unwrap() {
            reasons.push("Paused by you".to_string());
        }
        let s = self.monitor.last();
        if let Some(arr) = s["busy_processes"].as_array() {
            for p in arr.iter().filter_map(Value::as_str) {
                reasons.push(format!("{p} is running"));
            }
        }
        if let (Some(limit), Some(t)) = (self.limits.lock().unwrap().temp_limit_c, s["gpu"]["temp_c"].as_f64()) {
            if t >= limit {
                reasons.push(format!("GPU at {t}°C (limit {limit}°C)"));
            }
        }
        let mut cur = self.reasons.lock().unwrap();
        if *cur != reasons {
            *cur = reasons.clone();
            drop(cur);
            self.bus.emit(json!({"type": "governor", "paused": !reasons.is_empty(), "reasons": reasons}));
        }
    }

    async fn apply_power_limit(&self, watts: f64) {
        if proc::which("nvidia-smi").is_none() {
            self.bus.log("warn", "The GPU power cap needs nvidia-smi, which isn't installed.");
            return;
        }
        let w = format!("{}", watts as u64);
        let r = proc::run_str(&["sudo", "-n", "nvidia-smi", "-pl", &w], None, 10).await;
        if r.code != 0 {
            self.bus.log("warn", format!("Couldn't set the GPU power cap to {w} W. It needs root: add a sudoers rule for nvidia-smi -pl, or run it once yourself."));
        } else {
            self.bus.log("info", format!("GPU power cap set to {w} W."));
        }
    }
}
