//! First run: find the GPU and the model servers, pick a lineup that fits,
//! download it, write ocadox.config.json, check the models, try a question.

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

/// Model servers Ocadox knows how to find on this machine.
const PROBES: [(&str, &str, &str, &str); 4] = [
    ("ollama", "ollama", "http://127.0.0.1:11434", "/api/tags"),
    ("swap", "llama-swap", "http://127.0.0.1:8080", "/running"),
    ("llamacpp", "llamacpp", "http://127.0.0.1:8080", "/props"),
    ("lmstudio", "openai", "http://127.0.0.1:1234", "/v1/models"),
];

/// Where Ollama is: OLLAMA_HOST (as Ollama itself reads it: "host",
/// "host:port" or a URL), if it's on your own machines, else 127.0.0.1:11434.
pub fn ollama_url() -> String {
    if let Ok(h) = std::env::var("OLLAMA_HOST") {
        let h = h.trim().trim_end_matches('/');
        if !h.is_empty() {
            let with_scheme = if h.contains("://") { h.to_string() } else { format!("http://{h}") };
            let host = crate::net::host_of(&with_scheme);
            let url = if with_scheme.rsplit(':').next().map(|p| p.chars().all(|c| c.is_ascii_digit())).unwrap_or(false) && with_scheme.matches(':').count() >= 2 { with_scheme.clone() } else { format!("{with_scheme}:11434") };
            // 0.0.0.0 means "every address" to Ollama; it answers on 127.0.0.1.
            if host == "0.0.0.0" {
                return "http://127.0.0.1:11434".into();
            }
            if crate::net::is_local(&host) {
                return url;
            }
        }
    }
    "http://127.0.0.1:11434".into()
}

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
    let ollama = ollama_url();
    for (id, kind, url, path) in PROBES {
        let url = if id == "ollama" { ollama.as_str() } else { url };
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
/// A preset model at the longest context that fits `budget` GB (16K at
/// least, which agents need), or None if it doesn't fit even then.
fn fit_one(m: &ModelSpec, budget: f64) -> Option<ModelSpec> {
    let mut m = m.clone();
    if crate::hw::vram::estimate(&m, None).total > budget {
        m.ctx = (crate::hw::vram::max_context(&m, budget) / 4096 * 4096).min(m.ctx);
    }
    (m.ctx >= 16_384 && crate::hw::vram::estimate(&m, None).total <= budget).then_some(m)
}

/// The preset models already downloaded that fit (for `ocadox setup
/// --only-pulled`: a slow GPU, or a server where you picked the models).
pub fn pulled_lineup(vram_gb: f64, installed: &[String]) -> Vec<ModelSpec> {
    preset_models().iter().filter(|m| m.backend == "ollama" && pulled(installed, &m.model)).filter_map(|m| fit_one(m, vram_gb * 0.92)).collect()
}

pub fn lineup(vram_gb: f64) -> Vec<ModelSpec> {
    let budget = vram_gb * 0.92;
    let mut all = preset_models();
    if vram_gb < 12.0 {
        for m in &mut all {
            m.ctx = m.ctx.min(16_384);
        }
    }
    // A model that doesn't fit at its preset context gets the longest one that
    // does (down to 16K, which agents need); Ocadox raises it again once Ollama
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
    let size = if vram > 0.0 { vram } else { (ram * 0.5).max(4.0) };
    let best_at = |m: &ModelSpec| m.skills.iter().max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal)).map(|x| x.0.clone()).unwrap_or_default();
    let have: Vec<Value> = pulled_lineup(size, &installed).iter().map(|m| json!({"id": m.id, "model": m.model, "file_gb": m.file_gb, "ctx": m.ctx, "best": best_at(m)})).collect();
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
        "pulled_fit": have,
        "has_config": cfg.path.as_ref().map(|p| p.is_file()).unwrap_or(false),
        "models_configured": cfg.models.len(),
        "demo": engine.demo,
        "config_path": cfg.path.as_ref().map(|p| p.to_string_lossy().to_string()),
    })
}

/// Write ocadox.config.json with the chosen models and load it.
pub async fn apply(engine: &Arc<Engine>, ids: &[String]) -> Result<Value> {
    if engine.demo {
        bail!("This is the demo. Start Ocadox without --demo to set up your real models.");
    }
    if ids.is_empty() {
        bail!("Choose at least one model.");
    }
    let raw: Value = serde_json::from_str(PRESET)?;
    let vram = engine.monitor.last()["gpu"]["vram_total_gb"].as_f64().unwrap_or(0.0);
    let ram = engine.monitor.last()["ram_total_gb"].as_f64().unwrap_or(16.0);
    let size = if vram > 0.0 { vram } else { (ram * 0.5).max(4.0) };
    let mut sized = lineup(size);
    // Models chosen outside the lineup still get a context that fits.
    for m in preset_models() {
        if ids.contains(&m.id) && !sized.iter().any(|s| s.id == m.id) {
            if let Some(f) = fit_one(&m, size * 0.92) {
                sized.push(f);
            }
        }
    }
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
    let mut backs = vec![json!({"id": "ollama", "kind": "ollama", "url": ollama_url()})];
    for b in &found {
        if b["kind"] != "ollama" {
            backs.push(json!({"id": b["id"], "kind": b["kind"], "url": b["url"]}));
        }
    }
    let (path, workspace) = {
        let c = engine.cfg.read().unwrap();
        (c.path.clone().unwrap_or_else(|| std::path::Path::new(&c.workspace).join("ocadox.config.json")), c.workspace.clone())
    };
    if path.is_file() {
        let _ = std::fs::copy(&path, path.with_extension("json.bak"));
    }
    let mut out = json!({
        "_comment": "Written by Ocadox's setup. Edit freely; Improve > Set up models can rewrite it (the old one is kept as ocadox.config.json.bak).",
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
    let url = engine.cfg.read().unwrap().backends.iter().find(|b| b.kind == "ollama").map(|b| b.url.clone()).unwrap_or_else(ollama_url);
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

#[cfg(test)]
mod ollama_host_tests {
    use super::*;

    #[test]
    fn only_pulled_takes_the_downloaded_models_that_fit_a_k80() {
        let have = vec!["qwen3:14b".to_string(), "qwen3.5:9b".to_string(), "not-in-preset:7b".to_string()];
        let ids: Vec<String> = pulled_lineup(22.35, &have).into_iter().map(|m| m.id).collect();
        assert!(ids.contains(&"qwen3-14b".to_string()) && ids.contains(&"qwen3.5-9b".to_string()), "{ids:?}");
        assert_eq!(ids.len(), 2);
        // Far too small a GPU: nothing.
        assert!(pulled_lineup(2.0, &have).is_empty());
    }

    #[test]
    fn the_vps_lineups_give_the_brain_a_lobe_for_every_kind_of_step() {
        // The model lists gpu-node.sh pulls, per GPU size ("a|b": b if a won't run).
        let script = crate::vps::SCRIPT;
        let lists: Vec<(&str, f64)> = script
            .lines()
            .filter_map(|l| {
                let l = l.trim();
                let vram = if l.starts_with("MODELS=\"qwen3-coder:30b") { 22.35 } else if l.contains("-ge 40000 ]; then MODELS=") { 44.0 } else if l.contains("-ge 22000 ]; then MODELS=") { 24.0 } else if l.contains("-ge 14000 ]; then MODELS=") { 16.0 } else if l.starts_with("else MODELS=") { 12.0 } else { return None };
                Some((l.split("MODELS=\"").nth(1)?.split('"').next()?, vram))
            })
            .collect();
        assert_eq!(lists.len(), 5, "{lists:?}");
        let known: Vec<String> = preset_models().iter().map(|m| m.model.clone()).collect();
        for (list, vram) in lists {
            // Every name is one Ocadox has scores for.
            for name in list.split([' ', '|']) {
                assert!(known.contains(&name.to_string()), "{name} isn't a preset model");
            }
            // With each slot's first choice, every kind of step has a lobe.
            let first: Vec<String> = list.split(' ').map(|s| s.split('|').next().unwrap_or("").to_string()).collect();
            let got = pulled_lineup(vram, &first);
            for s in crate::config::SKILLS {
                assert!(got.iter().any(|m| m.skills.get(s).copied().unwrap_or(0.0) > 0.0), "{s} has no lobe on {vram} GB: {first:?}");
            }
            assert!(got.len() >= 4, "only {} lobes on {vram} GB", got.len());
            if vram == 22.35 {
                // The K80 uses its whole 24 GB: big models split over both GPUs.
                let big: Vec<&str> = got.iter().filter(|m| m.file_gb.unwrap_or(0.0) > 12.0).map(|m| m.id.as_str()).collect();
                assert!(big.len() >= 3, "the K80 should get models over 12 GB: {:?}", got.iter().map(|m| (&m.id, m.ctx)).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn ollama_host_is_read_like_ollama_reads_it() {
        let cases = [
            ("100.101.102.103", "http://100.101.102.103:11434"),
            ("100.101.102.103:11500", "http://100.101.102.103:11500"),
            ("http://192.168.1.9:11434/", "http://192.168.1.9:11434"),
            ("0.0.0.0:11434", "http://127.0.0.1:11434"),
            ("api.example.com", "http://127.0.0.1:11434"),
        ];
        for (env, want) in cases {
            std::env::set_var("OLLAMA_HOST", env);
            assert_eq!(ollama_url(), want, "{env}");
        }
        std::env::remove_var("OLLAMA_HOST");
        assert_eq!(ollama_url(), "http://127.0.0.1:11434");
    }
}
