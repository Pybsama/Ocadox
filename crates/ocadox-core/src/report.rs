//! `ocadox report`: one file with what's needed to understand a problem, to
//! attach to an issue or read yourself during the field test.
//!
//! In it: Ocadox and OS versions, the hardware, each backend and whether it
//! answers, each model and whether it's available and fits, the config with
//! keys and tokens removed, language servers, how each model's steps went,
//! and the errors from recent runs. Not in it: your task text or code, unless
//! you ask for task text with `--tasks`.

use crate::engine::Engine;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

const SECRET_WORDS: &[&str] = &["key", "token", "secret", "password", "passwd", "auth", "cookie"];

/// The config as JSON with anything secret-looking blanked out.
pub fn redact(v: &Value) -> Value {
    match v {
        Value::Object(o) => {
            let mut out = Map::new();
            for (k, x) in o {
                let secret = SECRET_WORDS.iter().any(|w| k.to_lowercase().contains(w)) && !matches!(x, Value::Bool(_) | Value::Null | Value::Number(_));
                let empty = x.as_str().map(|s| s.is_empty()).unwrap_or(false);
                out.insert(k.clone(), if secret && !empty { json!("(removed)") } else { redact(x) });
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(redact).collect()),
        // Keys passed in URLs (?key=...).
        Value::String(s) if s.contains("key=") || s.contains("token=") => {
            json!(regex::Regex::new(r"(?i)((?:api_)?key|token)=[^&\s]+").map(|re| re.replace_all(s, "$1=(removed)").to_string()).unwrap_or_default())
        }
        x => x.clone(),
    }
}

pub async fn build(engine: &Arc<Engine>, with_tasks: bool) -> Value {
    engine.monitor.refresh().await;
    engine.refresh_availability().await;
    let cfg = engine.cfg.read().unwrap().clone();
    let state = engine.state();

    let backends: Vec<Value> = cfg
        .backends
        .iter()
        .map(|b| {
            let used: Vec<&str> = cfg.models.iter().filter(|m| m.backend == b.id).map(|m| m.id.as_str()).collect();
            json!({"id": b.id, "kind": b.kind, "url": redact(&json!(b.url)), "machine": b.machine, "models": used})
        })
        .collect();
    let models: Vec<Value> = state["models"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| json!({"id": m["id"], "model": m["model"], "backend_kind": m["backend_kind"], "ctx": m["ctx"], "enabled": m["enabled"], "availability": m["availability"], "fits": m["fits"], "vram_gb": m["vram"]["total"], "max_ctx": m["max_ctx"], "skills": m["skills"]}))
        .collect();

    // How each model's steps went.
    let mut per: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    for o in engine.ledger.read_jsonl("outcomes.jsonl") {
        let m = o["model"].as_str().unwrap_or("?").to_string();
        let k = o["outcome"].as_str().unwrap_or("?").to_string();
        *per.entry(m).or_default().entry(k).or_default() += 1;
    }

    // Recent runs: state, models, errors. Task text only if asked.
    let runs_dir = cfg.state_dir().join("runs");
    let mut files: Vec<_> = std::fs::read_dir(&runs_dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    files.sort();
    let recent: Vec<Value> = files
        .iter()
        .rev()
        .take(15)
        .filter_map(|p| serde_json::from_str::<Value>(&std::fs::read_to_string(p).ok()?).ok())
        .map(|r| {
            let steps: Vec<Value> = r["steps"].as_array().into_iter().flatten().map(|s| json!({"kind": s["kind"], "model": s["model"], "status": s["status"], "attempts": s["attempts"]})).collect();
            let mut v = json!({"id": r["id"], "state": r["state"], "mode": r["mode"], "error": r["error"], "steps": steps, "receipt": r["receipt"]});
            if with_tasks {
                v["task"] = r["task"].clone();
            }
            v
        })
        .collect();

    let mut raw_cfg = serde_json::to_value(&cfg).unwrap_or_default();
    if let Some(o) = raw_cfg.as_object_mut() {
        o.remove("workspace");
    }
    let hw = engine.monitor.last();
    json!({
        "ocadox": env!("CARGO_PKG_VERSION"),
        "made": crate::now_secs() as u64,
        "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
        "hardware": {"gpu": hw["gpu"], "ram_total_gb": hw["ram_total_gb"], "cpu_count": hw["cpu_count"]},
        "governor": state["governor"],
        "offline": cfg.offline,
        "sandbox": {"mode": cfg.sandbox.mode, "approval": cfg.sandbox.approval},
        "backends": backends,
        "models": models,
        "routing": cfg.routing,
        "language_servers": crate::lsp::available(),
        "step_outcomes_by_model": per,
        "recent_runs": recent,
        "config": redact(&raw_cfg),
    })
}

/// Write the report next to your project's state and return its path.
pub async fn write(engine: &Arc<Engine>, with_tasks: bool) -> anyhow::Result<std::path::PathBuf> {
    let r = build(engine, with_tasks).await;
    let dir = engine.cfg.read().unwrap().state_dir();
    let p = dir.join(format!("ocadox-report-{}.json", crate::now_secs() as u64));
    std::fs::write(&p, serde_json::to_string_pretty(&r)?)?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_removed() {
        let v = json!({"backends": [{"api_key": "sk-abc", "url": "https://x/v1?key=zzz&a=1", "token": ""}], "machines": [{"token": "deadbeef"}], "keep_alive": "5m", "tokens": 3});
        let r = redact(&v).to_string();
        assert!(!r.contains("sk-abc") && !r.contains("deadbeef") && !r.contains("zzz"), "{r}");
        assert!(r.contains("5m"), "ordinary settings stay");
        assert!(r.contains("\"tokens\":3"));
    }
}
