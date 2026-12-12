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
    has_smi: bool,
    cpu_count: usize,
}

impl Monitor {
    pub fn new(watch: Vec<String>, demo: bool) -> Self {
        let cpu_count = std::fs::read_to_string("/proc/cpuinfo")
            .map(|s| s.lines().filter(|l| l.starts_with("processor")).count())
            .unwrap_or(1)
            .max(1);
        Self { last: Mutex::new(json!({})), watch: Mutex::new(watch), demo, has_smi: proc::which("nvidia-smi").is_some(), cpu_count }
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

    pub async fn sample(&self) -> Value {
        let load: f64 = std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|s| s.split_whitespace().next().and_then(|x| x.parse().ok()))
            .unwrap_or(0.0);
        let (used, total) = ram();
        json!({
            "gpu": self.gpu().await,
            "cpu_load": load,
            "cpu_count": self.cpu_count,
            "ram_used_gb": used,
            "ram_total_gb": total,
            "busy_processes": self.busy(),
            "gpu_apps": self.gpu_apps().await,
        })
    }

    async fn gpu(&self) -> Value {
        if self.has_smi {
            let r = proc::run_str(
                &["nvidia-smi", "--query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw,power.limit", "--format=csv,noheader,nounits"],
                None,
                5,
            )
            .await;
            if r.code == 0 {
                if let Some(line) = r.out.lines().next() {
                    let c: Vec<&str> = line.split(',').map(str::trim).collect();
                    let f = |i: usize| c.get(i).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
                    return json!({
                        "name": c.first().copied().unwrap_or("GPU"),
                        "vram_used_gb": (f(1) / 1024.0 * 100.0).round() / 100.0,
                        "vram_total_gb": (f(2) / 1024.0 * 100.0).round() / 100.0,
                        "util_pct": f(3), "temp_c": f(4), "power_w": f(5), "power_limit_w": f(6),
                    });
                }
            }
        }
        if self.demo {
            let loaded: f64 = MOCK_VRAM.lock().unwrap().as_ref().map(|m| m.values().sum()).unwrap_or(0.0);
            let busy = loaded > 3.0;
            let mut rng = rand::thread_rng();
            return json!({
                "name": "Simulated RTX 3090",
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
        if !self.has_smi {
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

    /// Which of the watched process names are running right now.
    fn busy(&self) -> Vec<String> {
        let want: Vec<String> = self.watch.lock().unwrap().iter().map(|s| s.to_lowercase()).collect();
        if want.is_empty() {
            return vec![];
        }
        let mut found = std::collections::BTreeSet::new();
        if let Ok(rd) = std::fs::read_dir("/proc") {
            for e in rd.flatten() {
                let name = e.file_name();
                if !name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                if let Ok(comm) = std::fs::read_to_string(e.path().join("comm")) {
                    let comm = comm.trim().to_lowercase();
                    for w in &want {
                        if !comm.is_empty() && comm.contains(w.as_str()) {
                            found.insert(w.clone());
                        }
                    }
                }
            }
        }
        found.into_iter().collect()
    }
}

fn ram() -> (f64, f64) {
    let info = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let get = |key: &str| {
        info.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|x| x.parse::<f64>().ok())
            .unwrap_or(0.0)
            / 1_048_576.0
    };
    let total = get("MemTotal:");
    let avail = get("MemAvailable:");
    (((total - avail) * 10.0).round() / 10.0, (total * 10.0).round() / 10.0)
}
