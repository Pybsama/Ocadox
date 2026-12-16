//! Your house as the cluster: other computers' GPUs as more lobes.
//!
//! On each other machine, run Ollama listening on your network
//! (`OLLAMA_HOST=0.0.0.0`) and `lobe node`, which reports its GPU and the
//! models it has. On your main machine, **Add a machine** with the node's
//! address and token: Lobe adds that machine's Ollama as a backend, adds the
//! models it already has as lobes, and gives the machine its own VRAM budget,
//! so a vision model can run on the Mac while the coder runs on the 3090.
//!
//! A machine can be slower than this one (`speed`, set for old datacenter
//! GPUs such as a K80 on a VPS): the brain uses it while the fast GPU is
//! busy. scripts/gpu-node.sh sets up a VPS or rented GPU (ollama37 on a K80) over Tailscale.

use crate::engine::Engine;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

fn http() -> reqwest::Client {
    reqwest::Client::builder().timeout(Duration::from_secs(4)).build().unwrap()
}

/// Ask a node for its stats.
pub async fn stats(url: &str, token: &str) -> Result<Value> {
    let url = url.trim_end_matches('/');
    let r = http().get(format!("{url}/node/stats")).header("x-lobe-token", token).send().await.map_err(|e| anyhow!("Couldn't reach {url}: {e}"))?;
    if r.status().as_u16() == 401 {
        bail!("The node at {url} turned down the token. Copy it again from the node's terminal.");
    }
    if !r.status().is_success() {
        bail!("{url} answered {}", r.status());
    }
    Ok(r.json().await?)
}

/// Poll every machine with a node, every few seconds.
pub fn watch(engine: Arc<Engine>) {
    tokio::spawn(async move {
        loop {
            let list = engine.cfg.read().unwrap().machines.clone();
            for m in list {
                let (Some(url), Some(tok)) = (m.node_url.clone(), m.token.clone()) else { continue };
                let v = match stats(&url, &tok).await {
                    Ok(s) => json!({"online": true, "stats": s, "at": crate::now_secs()}),
                    Err(e) => json!({"online": false, "error": e.to_string(), "at": crate::now_secs()}),
                };
                engine.machine_stats.lock().unwrap().insert(m.id.clone(), v);
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

fn slug(s: &str) -> String {
    let t: String = s.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let t = t.trim_matches('-').to_string();
    if t.is_empty() { "machine".into() } else { t }
}

/// Add a machine by its node's address and token. Its Ollama becomes a
/// backend, and every preset model it already has becomes a lobe there.
pub async fn add(engine: &Arc<Engine>, node_url: &str, token: &str) -> Result<Value> {
    let node_url = node_url.trim().trim_end_matches('/').to_string();
    let node_url = if node_url.starts_with("http") { node_url } else { format!("http://{node_url}") };
    let s = stats(&node_url, token.trim()).await?;
    let host = crate::net::host_of(&node_url);
    let name = s["hostname"].as_str().unwrap_or(&host).to_string();
    let id = slug(&name);
    if id == "local" {
        bail!("That's a reserved name. Rename the machine and try again.");
    }
    let gpu = &s["hw"]["gpu"];
    let ram = s["hw"]["ram_total_gb"].as_f64().unwrap_or(0.0);
    // Without an NVIDIA GPU (a Mac, say), models live in shared memory: use most of it.
    let vram = gpu["vram_total_gb"].as_f64().filter(|v| *v > 0.0).unwrap_or((ram * 0.7).floor());
    // The node says where its Ollama answers (it may listen only on the
    // Tailscale address); otherwise the usual port on the node's address.
    let ollama_port = s["ollama_url"].as_str().and_then(|u| u.rsplit(':').next()).and_then(|p| p.trim_end_matches('/').parse::<u16>().ok()).unwrap_or(11434);
    let ollama_url = format!("http://{host}:{ollama_port}");
    let speed = gpu["name"].as_str().and_then(old_gpu_speed);
    let installed: Vec<String> = s["ollama_models"].as_array().into_iter().flatten().filter_map(|m| m.as_str().map(String::from)).collect();
    let backend_id = format!("{id}-ollama");
    let preset: Value = serde_json::from_str(crate::setup::PRESET)?;
    let mut models: Vec<Value> = vec![];
    for m in preset["models"].as_array().into_iter().flatten() {
        let Some(name) = m["model"].as_str() else { continue };
        if m["backend"] != "ollama" || !crate::engine::has_model(&installed, name) {
            continue;
        }
        let mut m = m.clone();
        m.as_object_mut().map(|o| o.remove("_group"));
        m["id"] = json!(format!("{}@{id}", m["id"].as_str().unwrap_or(name)));
        m["backend"] = json!(backend_id);
        m["enabled"] = json!(true);
        m["resident"] = json!(false);
        models.push(m);
    }
    let path = engine.cfg.read().unwrap().path.clone().ok_or_else(|| anyhow!("Lobe has no config file to add the machine to. Run the setup first."))?;
    let workspace = engine.cfg.read().unwrap().workspace.clone();
    let text = std::fs::read_to_string(&path).map_err(|_| anyhow!("Lobe has no config file yet. Run the setup first."))?;
    let mut raw: Value = serde_json::from_str(&text)?;
    let mut machine = json!({"id": id, "name": name, "vram_gb": vram, "node_url": node_url, "token": token.trim()});
    if let Some(sp) = speed {
        machine["speed"] = json!(sp);
    }
    let arr = |raw: &mut Value, k: &str| -> Vec<Value> { raw[k].as_array().cloned().unwrap_or_default() };
    let mut machines = arr(&mut raw, "machines");
    machines.retain(|m| m["id"] != id.as_str());
    machines.push(machine);
    let mut backends = arr(&mut raw, "backends");
    backends.retain(|b| b["id"] != backend_id.as_str());
    backends.push(json!({"id": backend_id, "kind": "ollama", "url": ollama_url, "machine": id}));
    let mut all_models = arr(&mut raw, "models");
    all_models.retain(|m| m["backend"] != backend_id.as_str());
    all_models.extend(models.clone());
    raw["machines"] = json!(machines);
    raw["backends"] = json!(backends);
    raw["models"] = json!(all_models);
    std::fs::write(&path, serde_json::to_string_pretty(&raw)? + "\n")?;
    let cfg = crate::Config::load(&path, Some(&workspace))?;
    engine.reload(cfg);
    engine.refresh_availability().await;
    Ok(json!({
        "id": id, "name": name, "vram_gb": vram, "gpu": gpu["name"], "speed": speed, "models": models.iter().map(|m| m["id"].clone()).collect::<Vec<_>>(),
        "ollama_reachable": !installed.is_empty() || s["ollama_up"] == true,
    }))
}

/// Old datacenter GPUs, next to an RTX 3090 for running models: the brain
/// gives them work when the fast GPU is busy. (You can change `speed` for
/// the machine in lobe.config.json.)
/// A Kepler GPU (Tesla K80, K40, ...): ggml (Ollama, stable-diffusion.cpp)
/// can still be built for it, current PyTorch can't use it.
pub fn kepler(name: &str) -> bool {
    let n = name.to_uppercase();
    ["K80", "K40", "K20", "K10"].iter().any(|k| n.contains(&format!("TESLA {k}")) || n.contains(&format!(" {k}")) || n.starts_with(k))
}

pub fn old_gpu_speed(name: &str) -> Option<f64> {
    let n = name.to_uppercase();
    if ["K80", "K40", "K20", "K10"].iter().any(|k| n.contains(k)) {
        Some(0.2)
    } else if ["M40", "M60", "M10", "M4 ", "P4 ", "P40", "P100"].iter().any(|k| n.contains(k) || n.ends_with(k.trim())) {
        Some(if n.contains('P') { 0.4 } else { 0.3 })
    } else {
        None
    }
}

pub fn remove(engine: &Arc<Engine>, id: &str) -> Result<()> {
    let path = engine.cfg.read().unwrap().path.clone().ok_or_else(|| anyhow!("No config file."))?;
    let workspace = engine.cfg.read().unwrap().workspace.clone();
    let mut raw: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
    let backends: Vec<String> = raw["backends"].as_array().into_iter().flatten().filter(|b| b["machine"] == id).filter_map(|b| b["id"].as_str().map(String::from)).collect();
    for (k, keep) in [("machines", "id"), ("backends", "machine")] {
        if let Some(a) = raw[k].as_array_mut() {
            a.retain(|x| x[keep] != id);
        }
    }
    if let Some(a) = raw["models"].as_array_mut() {
        a.retain(|m| !backends.iter().any(|b| m["backend"] == b.as_str()));
    }
    // With no other machine left, models run on this computer again.
    if raw["machines"].as_array().map(|a| a.is_empty()).unwrap_or(true) && raw["local_gpu"] == false {
        raw["local_gpu"] = json!(true);
    }
    std::fs::write(&path, serde_json::to_string_pretty(&raw)? + "\n")?;
    engine.reload(crate::Config::load(&path, Some(&workspace))?);
    engine.machine_stats.lock().unwrap().remove(id);
    Ok(())
}

/// For the app: this machine plus the others, with what Lobe has loaded where.
pub fn status(engine: &Engine) -> Value {
    let cfg = engine.cfg.read().unwrap().clone();
    let st = engine.machine_stats.lock().unwrap().clone();
    let mut out = vec![json!({
        "id": "local", "name": "This computer", "vram_gb": engine.scheduler.budget(), "used_gb": engine.scheduler.used(), "online": true,
        "gpu": engine.monitor.last()["gpu"], "runs_models": cfg.local_gpu,
        "models_run_on": match (cfg.local_gpu, cfg.remote_gpus && !cfg.machines.is_empty()) { (true, true) => "both", (false, _) => "elsewhere", _ => "here" },
    })];
    for m in &cfg.machines {
        let s = st.get(&m.id).cloned().unwrap_or(json!({}));
        out.push(json!({
            "id": m.id, "name": m.name, "vram_gb": m.vram_gb, "used_gb": engine.scheduler.used_on(&m.id),
            "online": s["online"], "error": s["error"], "gpu": s["stats"]["hw"]["gpu"], "node": m.node_url, "speed": m.speed.unwrap_or(1.0),
            "models": cfg.models.iter().filter(|x| cfg.backends.iter().any(|b| b.id == x.backend && b.machine.as_deref() == Some(m.id.as_str()))).map(|x| x.id.clone()).collect::<Vec<_>>(),
        }));
    }
    json!(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_gpus_are_marked_slower() {
        assert_eq!(old_gpu_speed("2× Tesla K80"), Some(0.2));
        assert_eq!(old_gpu_speed("Tesla P40"), Some(0.4));
        assert_eq!(old_gpu_speed("Tesla M40 24GB"), Some(0.3));
        assert_eq!(old_gpu_speed("NVIDIA GeForce RTX 3090"), None);
        assert_eq!(old_gpu_speed("NVIDIA GeForce RTX 4060"), None);
        assert!(kepler("2× Tesla K80") && kepler("Tesla K40m"));
        assert!(!kepler("NVIDIA GeForce RTX 3090") && !kepler("Tesla P40") && !kepler("NVIDIA A100-SXM4-80GB"));
    }
}
