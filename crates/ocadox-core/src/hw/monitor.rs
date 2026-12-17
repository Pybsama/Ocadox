//! Samples GPU, CPU and RAM every couple of seconds and emits "hw" events.

use crate::backends::MOCK_VRAM;
use crate::events::Bus;
use crate::proc;
use rand::Rng;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Monitor {
    pub last: Mutex<Value>,
    watch: Mutex<Vec<String>>,
    demo: bool,
    vendor: super::gpu::Vendor,
    cpu_count: usize,
    sys: Mutex<sysinfo::System>,
}

impl Monitor {
    pub fn new(watch: Vec<String>, demo: bool) -> Self {
        let cpu_count = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        Self { last: Mutex::new(json!({})), watch: Mutex::new(watch), demo, vendor: super::gpu::detect(), cpu_count, sys: Mutex::new(sysinfo::System::new()) }
    }

    pub fn start(self: &Arc<Self>, bus: Bus) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let s = me.sample().await;
                *me.last.lock().unwrap() = s.clone();
                bus.emit(json!({"type": "hw", "sample": s}));
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    pub fn set_watch(&self, names: Vec<String>) {
        *self.watch.lock().unwrap() = names;
    }

    pub fn last(&self) -> Value {
        self.last.lock().unwrap().clone()
    }

    /// Take a sample now and keep it, for one-shot commands with no monitor loop.
    pub async fn refresh(&self) -> Value {
        let s = self.sample().await;
        *self.last.lock().unwrap() = s.clone();
        s
    }

    pub async fn sample(&self) -> Value {
        let (load, used, total) = {
            let mut sys = self.sys.lock().unwrap();
            sys.refresh_memory();
            sys.refresh_cpu_usage();
            let gb = |b: u64| (b as f64 / 1073741824.0 * 10.0).round() / 10.0;
            let total = sys.total_memory();
            let used = total.saturating_sub(sys.available_memory());
            // Load average where there is one; Windows has none, so use CPU use in cores.
            let la = sysinfo::System::load_average().one;
            let load = if cfg!(windows) || la == 0.0 { (sys.global_cpu_usage() as f64 / 100.0 * self.cpu_count as f64 * 100.0).round() / 100.0 } else { la };
            (load, gb(used), gb(total))
        };
        let gpu = self.gpu().await;
        // The driver is there but the GPU doesn't answer: say why.
        let gpu_error = if gpu.is_null() && !self.demo && self.vendor == super::gpu::Vendor::Nvidia { super::gpu::nvidia_trouble().await } else { None };
        json!({
            "gpu": gpu,
            "gpu_error": gpu_error,
            "cpu_load": load,
            "cpu_count": self.cpu_count,
            "ram_used_gb": used,
            "ram_total_gb": total,
            "busy_processes": self.busy().await,
            "gpu_apps": self.gpu_apps().await,
        })
    }

    async fn gpu(&self) -> Value {
        let real = super::gpu::read(self.vendor).await;
        if !real.is_null() {
            return real;
        }
        if self.demo {
            let loaded: f64 = MOCK_VRAM.lock().unwrap().as_ref().map(|m| m.values().sum()).unwrap_or(0.0);
            let busy = loaded > 3.0;
            let mut rng = rand::thread_rng();
            return json!({
                "name": "Simulated RTX 3090", "vendor": "nvidia", "unified": false,
                "vram_used_gb": ((0.4 + loaded) * 100.0).round() / 100.0,
                "vram_total_gb": 24.0,
                "util_pct": if busy { rng.gen_range(55..97) } else { rng.gen_range(0..4) },
                "temp_c": if busy { rng.gen_range(62..71) } else { 41 },
                "power_w": if busy { rng.gen_range(230..300) } else { 28 },
                "power_limit_w": 300,
            });
        }
        Value::Null
    }

    async fn gpu_apps(&self) -> Value {
        if self.vendor != super::gpu::Vendor::Nvidia {
            return json!([]);
        }
        let r = proc::run_str(&["nvidia-smi", "--query-compute-apps=pid,process_name,used_memory", "--format=csv,noheader,nounits"], None, 5).await;
        let apps: Vec<Value> = r
            .out
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let c: Vec<&str> = l.split(',').map(str::trim).collect();
                json!({
                    "pid": c.first().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0),
                    "name": c.get(1).map(|n| n.rsplit('/').next().unwrap_or(n)).unwrap_or(""),
                    "gb": c.get(2).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0) / 1024.0,
                })
            })
            .collect();
        Value::Array(apps)
    }

    /// Lowercased names of running processes.
    fn process_names(&self) -> Vec<String> {
        let mut sys = self.sys.lock().unwrap();
        sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
        sys.processes().values().map(|p| p.name().to_string_lossy().to_lowercase()).collect()
    }

    /// Which of the watched process names are running right now.
    async fn busy(&self) -> Vec<String> {
        let want: Vec<String> = self.watch.lock().unwrap().iter().map(|s| s.to_lowercase()).collect();
        if want.is_empty() {
            return vec![];
        }
        let names = self.process_names();
        let mut found = std::collections::BTreeSet::new();
        for n in &names {
            for w in &want {
                if !n.is_empty() && n.contains(w.as_str()) {
                    found.insert(w.clone());
                }
            }
        }
        found.into_iter().collect()
    }
}

