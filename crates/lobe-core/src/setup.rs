//! First run: find the GPU and the model servers, pick a lineup that fits,
//! download it, write lobe.config.json, check the models, try a question.

use crate::config::{Config, ModelSpec};
use crate::engine::Engine;
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

/// The big 3090 lineup; smaller cards get a subset of it.
pub const PRESET: &str = include_str!("../../../config/models.3090.json");

const SKILLS: [&str; 5] = ["code", "reason", "plan", "vision", "fast"];

/// Model servers Lobe knows how to find on this machine.
const PROBES: [(&str, &str, &str, &str); 4] = [
    ("ollama", "ollama", "http://127.0.0.1:11434", "/api/tags"),
    ("swap", "llama-swap", "http://127.0.0.1:8080", "/running"),
    ("llamacpp", "llamacpp", "http://127.0.0.1:8080", "/props"),
    ("lmstudio", "openai", "http://127.0.0.1:1234", "/v1/models"),
];

async fn probe(http: &reqwest::Client, url: &str, path: &str) -> Option<Value> {
    let r = http.get(format!("{url}{path}")).send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    Some(r.json().await.unwrap_or(json!({})))
}

/// What's running here.
pub async fn backends() -> Vec<Value> {
    let http = reqwest::Client::builder().timeout(Duration::from_millis(1500)).build().unwrap();
    let mut out = vec![];
    let mut port_8080_taken = false;
    for (id, kind, url, path) in PROBES {
        if url.ends_with(":8080") && port_8080_taken {
            continue;
        }
        let Some(j) = probe(&http, url, path).await else { continue };
        if url.ends_with(":8080") {
            port_8080_taken = true;
        }
        let models: Vec<String> = match kind {
            "ollama" => j["models"].as_array().into_iter().flatten().filter_map(|m| m["name"].as_str().map(String::from)).collect(),
            _ => probe(&http, url, "/v1/models").await.map(|m| m["data"].as_array().into_iter().flatten().filter_map(|x| x["id"].as_str().map(String::from)).collect()).unwrap_or_default(),
        };
        out.push(json!({"id": id, "kind": kind, "url": url, "models": models}));
    }
    out
}

fn preset_models() -> Vec<ModelSpec> {
    let raw: Value = serde_json::from_str(PRESET).unwrap_or_default();
    raw["models"].as_array().into_iter().flatten().filter_map(|m| serde_json::from_value::<ModelSpec>(m.clone()).ok()).filter(|m| m.enabled && m.backend == "ollama").collect()
}

/// A lineup for `vram_gb`: an always-loaded small model, then the two best
/// models for each kind of work that fit with room for their context.
pub fn lineup(vram_gb: f64) -> Vec<ModelSpec> {
    let budget = vram_gb * 0.92;
    let mut all = preset_models();
    if vram_gb < 12.0 {
        for m in &mut all {
            m.ctx = m.ctx.min(16_384);
        }
    }
    // A model that doesn't fit at its preset context gets the longest one that
    // does (down to 16K, which agents need); Lobe raises it again once Ollama
    // reports the model's exact layout.
    let mut fits: Vec<ModelSpec> = all
        .iter()
        .filter_map(|m| {
            let mut m = m.clone();
            if crate::hw::vram::estimate(&m, None).total > budget {
                m.ctx = (crate::hw::vram::max_context(&m, budget) / 4096 * 4096).min(m.ctx);
            }
            (m.ctx >= 16_384).then_some(m)
        })
        .collect();
    // Every kind of work gets a model: if none fits as configured, take the
    // smallest one that does that work and shorten its context until it fits.
    for s in SKILLS {
        if fits.iter().any(|m| m.skills.get(s).copied().unwrap_or(0.0) > 0.0) {
            continue;
        }
        let mut c: Vec<&ModelSpec> = all.iter().filter(|m| m.skills.get(s).copied().unwrap_or(0.0) > 0.0).collect();
        c.sort_by(|a, b| a.file_gb.partial_cmp(&b.file_gb).unwrap_or(std::cmp::Ordering::Equal));
        if let Some(m) = c.first() {
            let mut m = (*m).clone();
            while m.ctx > 8192 && crate::hw::vram::estimate(&m, None).total > budget {
                m.ctx /= 2;
            }
            if crate::hw::vram::estimate(&m, None).total <= budget && !fits.iter().any(|f| f.id == m.id) {
                fits.push(m);
            }
        }
    }
    let mut pick: BTreeSet<String> = BTreeSet::new();
    if let Some(r) = fits.iter().filter(|m| m.resident).min_by(|a, b| a.file_gb.partial_cmp(&b.file_gb).unwrap_or(std::cmp::Ordering::Equal)) {
        pick.insert(r.id.clone());
    }
    for s in SKILLS {
        let mut c: Vec<&ModelSpec> = fits.iter().filter(|m| m.skills.get(s).copied().unwrap_or(0.0) > 0.0).collect();
        c.sort_by(|a, b| b.skills[s].partial_cmp(&a.skills[s]).unwrap_or(std::cmp::Ordering::Equal));
        for m in c.into_iter().take(2) {
            pick.insert(m.id.clone());
        }
    }
    fits.into_iter().filter(|m| pick.contains(&m.id)).collect()
}

fn pulled(installed: &[String], name: &str) -> bool {
    crate::engine::has_model(installed, name)
}

/// Everything the wizard's first screen needs.
pub async fn scan(engine: &Engine) -> Value {
    let hw = engine.monitor.last();
    let gpu = hw["gpu"].clone();
    let vram = gpu["vram_total_gb"].as_f64().unwrap_or(0.0);
    let found = backends().await;
    let installed: Vec<String> = found.iter().filter(|b| b["kind"] == "ollama").flat_map(|b| b["models"].as_array().cloned().unwrap_or_default()).filter_map(|m| m.as_str().map(String::from)).collect();
    // No GPU: models run in system RAM, so size by half of it.
    let ram = hw["ram_total_gb"].as_f64().unwrap_or(16.0);
    let picks = lineup(if vram > 0.0 { vram } else { (ram * 0.5).max(4.0) });
    let list: Vec<Value> = picks
        .iter()
        .map(|m| {
            let best = m.skills.iter().max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal)).map(|x| x.0.clone()).unwrap_or_default();
            json!({"id": m.id, "model": m.model, "file_gb": m.file_gb, "skills": m.skills, "best": best, "resident": m.resident, "vision": m.vision, "pulled": pulled(&installed, &m.model)})
        })
        .collect();
    let download: f64 = picks.iter().filter(|m| !pulled(&installed, &m.model)).map(|m| m.file_gb.unwrap_or(0.0)).sum();
    let cfg = engine.cfg.read().unwrap();
    json!({
        "gpu": gpu, "vram_gb": vram, "ram_gb": hw["ram_total_gb"],
        "backends": found,
        "lineup": list, "download_gb": (download * 10.0).round() / 10.0,
        "has_config": cfg.path.as_ref().map(|p| p.is_file()).unwrap_or(false),
        "models_configured": cfg.models.len(),
        "demo": engine.demo,
        "config_path": cfg.path.as_ref().map(|p| p.to_string_lossy().to_string()),
    })
}

/// Write lobe.config.json with the chosen models and load it.
pub async fn apply(engine: &Arc<Engine>, ids: &[String]) -> Result<Value> {
    if engine.demo {
        bail!("This is the demo. Start Lobe without --demo to set up your real models.");
    }
    if ids.is_empty() {
        bail!("Choose at least one model.");
    }
    let raw: Value = serde_json::from_str(PRESET)?;
    let vram = engine.monitor.last()["gpu"]["vram_total_gb"].as_f64().unwrap_or(0.0);
    let ram = engine.monitor.last()["ram_total_gb"].as_f64().unwrap_or(16.0);
    let sized = lineup(if vram > 0.0 { vram } else { (ram * 0.5).max(4.0) });
    let models: Vec<Value> = raw["models"].as_array().into_iter().flatten().filter(|m| m["id"].as_str().map(|id| ids.iter().any(|x| x == id)).unwrap_or(false)).cloned().map(|mut m| {
        m.as_object_mut().map(|o| o.remove("_group"));
        m["enabled"] = json!(true);
        // Keep any context the lineup shortened to fit this machine.
        if let Some(s) = sized.iter().find(|s| m["id"] == s.id.as_str()) {
            m["ctx"] = json!(s.ctx);
        }
        m
    }).collect();
    let found = backends().await;
    let mut backs = vec![json!({"id": "ollama", "kind": "ollama", "url": "http://127.0.0.1:11434"})];
    for b in &found {
        if b["kind"] != "ollama" {
            backs.push(json!({"id": b["id"], "kind": b["kind"], "url": b["url"]}));
        }
    }
    let (path, workspace) = {
        let c = engine.cfg.read().unwrap();
        (c.path.clone().unwrap_or_else(|| std::path::Path::new(&c.workspace).join("lobe.config.json")), c.workspace.clone())
    };
    if path.is_file() {
        let _ = std::fs::copy(&path, path.with_extension("json.bak"));
    }
    let mut out = json!({
        "_comment": "Written by Lobe's setup. Edit freely; Improve > Set up models can rewrite it (the old one is kept as lobe.config.json.bak).",
        "backends": backs,
        "models": models,
        "search": {"embed_model": "nomic-embed-text", "embed_backend": "ollama"},
    });
    // Network-off sandbox for agent commands where this machine has one built in.
    if let Some(mode) = sandbox_for_this_os() {
        out["sandbox"] = json!({"mode": mode});
    }
    std::fs::write(&path, serde_json::to_string_pretty(&out)? + "\n")?;
    let cfg = Config::load(&path, Some(&workspace))?;
    engine.reload(cfg);
    engine.refresh_availability().await;
    Ok(json!({"path": path.to_string_lossy(), "models": models.len()}))
}

/// Download Ollama models, reporting progress as "pull" events.
pub async fn pull(engine: &Arc<Engine>, names: &[String]) -> Result<()> {
    use futures_util::StreamExt;
    if engine.demo {
        for n in names {
            for pct in [10, 40, 75, 100] {
                engine.bus.emit(json!({"type": "pull", "model": n, "status": if pct == 100 { "done" } else { "downloading" }, "pct": pct}));
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
        return Ok(());
    }
    let url = engine.cfg.read().unwrap().backends.iter().find(|b| b.kind == "ollama").map(|b| b.url.clone()).unwrap_or_else(|| "http://127.0.0.1:11434".into());
    let http = reqwest::Client::new();
    for n in names {
        let resp = http.post(format!("{}/api/pull", url.trim_end_matches('/'))).json(&json!({"model": n, "stream": true})).send().await.map_err(|e| anyhow::anyhow!("Ollama isn't answering: {e}"))?;
        let mut stream = resp.bytes_stream();
        let mut buf = String::new();
        let mut last = -1i64;
        while let Some(chunk) = stream.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(nl) = buf.find('\n') {
                let line: String = buf.drain(..=nl).collect();
                let Ok(j) = serde_json::from_str::<Value>(line.trim()) else { continue };
                if let Some(e) = j["error"].as_str() {
                    bail!("Couldn't download {n}: {e}");
                }
                let pct = match (j["completed"].as_f64(), j["total"].as_f64()) {
                    (Some(c), Some(t)) if t > 0.0 => (c / t * 100.0) as i64,
                    _ => last.max(0),
                };
                if pct != last || j["status"] == "success" {
                    last = pct;
                    engine.bus.emit(json!({"type": "pull", "model": n, "status": if j["status"] == "success" { "done" } else { "downloading" }, "pct": if j["status"] == "success" { 100 } else { pct }}));
                }
            }
        }
    }
    engine.refresh_availability().await;
    Ok(())
}

/// bubblewrap on Linux when it's installed, sandbox-exec on macOS.
pub fn sandbox_for_this_os() -> Option<&'static str> {
    if cfg!(target_os = "macos") && crate::proc::which("sandbox-exec").is_some() {
        Some("seatbelt")
    } else if cfg!(target_os = "linux") && crate::proc::which("bwrap").is_some() {
        Some("bwrap")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lineups_fit_the_card() {
        let small = lineup(8.0);
        let big = lineup(24.0);
        assert!(!small.is_empty() && big.len() >= small.len());
        for m in &small {
            assert!(crate::hw::vram::estimate(m, None).total <= 8.0 * 0.92, "{} doesn't fit 8 GB", m.id);
        }
        assert!(big.iter().any(|m| m.skills.contains_key("vision")), "a vision model for the look step");
        assert!(big.iter().any(|m| m.resident), "an always-loaded helper");
        for vram in [8.0, 12.0, 24.0] {
            let l = lineup(vram);
            for s in SKILLS {
                assert!(l.iter().any(|m| m.skills.get(s).copied().unwrap_or(0.0) > 0.0), "{vram} GB has no {s} model: {:?}", l.iter().map(|m| &m.id).collect::<Vec<_>>());
            }
        }
    }
}
