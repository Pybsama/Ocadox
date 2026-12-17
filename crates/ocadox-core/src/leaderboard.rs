//! A shared leaderboard: what local models actually do on real work, on real
//! GPUs, measured by `ocadox bench mine`.
//!
//! `ocadox bench share` turns your latest results into two files:
//!   - a CSV in LocalBench's import format (model,category,score,tok_s)
//!   - a JSON submission: model names, scores, GPU and VRAM. Never your task
//!     text, file names or code.
//!
//! With `--send` (and `leaderboard_url` set) the JSON is posted to a board.
//! `ocadox board-server` is that board: a page and a JSON feed anyone can host.

use crate::engine::Engine;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const FORMAT: u64 = 1;

/// Build the submission from a `bench mine` report.
pub fn submission(engine: &Engine, report: &Value) -> Result<Value> {
    let skill = report["skill"].as_str().ok_or_else(|| anyhow!("That isn't a leaderboard report."))?;
    let cfg = engine.cfg.read().unwrap().clone();
    let hw = engine.monitor.last();
    let rows: Vec<Value> = report["models"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let id = r["model"].as_str().unwrap_or("");
            // Your ids are local names; the model tag is what others can look up.
            let m = cfg.model(id).ok();
            let name = m.map(|m| m.model.clone()).unwrap_or_else(|| id.to_string());
            let n = report["tasks"].as_f64().unwrap_or(1.0).max(1.0);
            json!({
                "model": name, "category": skill, "score": r["score"],
                "first_try": (r["first_try"].as_f64().unwrap_or(0.0) / n * 100.0).round(),
                "avg_seconds": r["avg_seconds"], "look": r["look"],
                "ctx": m.map(|m| m.ctx), "trained": m.map(|m| m.trained_from.is_some()).unwrap_or(false),
            })
        })
        .collect();
    if rows.is_empty() {
        bail!("That report has no models in it.");
    }
    Ok(json!({
        "format": FORMAT, "ocadox": env!("CARGO_PKG_VERSION"), "at": crate::now_secs() as u64,
        "gpu": hw["gpu"]["name"].as_str().unwrap_or("unknown"), "vram_gb": hw["gpu"]["vram_total_gb"].as_f64().unwrap_or(0.0).round(),
        "tasks": report["tasks"], "rows": rows,
    }))
}

/// LocalBench's import format.
pub fn csv(sub: &Value) -> String {
    let mut s = String::from("model,category,score,tok_s\n");
    for r in sub["rows"].as_array().into_iter().flatten() {
        let q = |v: &str| if v.contains(',') || v.contains('"') { format!("\"{}\"", v.replace('"', "\"\"")) } else { v.to_string() };
        s += &format!("{},{},{},\n", q(r["model"].as_str().unwrap_or("")), q(r["category"].as_str().unwrap_or("")), r["score"].as_f64().unwrap_or(0.0));
    }
    s
}

/// Write the CSV and JSON next to the report; returns their paths.
pub fn share(engine: &Engine, report_path: Option<&std::path::Path>) -> Result<Value> {
    let dir = engine.cfg.read().unwrap().state_dir().join("bench");
    let path = report_path.map(|p| p.to_path_buf()).unwrap_or_else(|| dir.join("latest.json"));
    let report: Value = serde_json::from_str(&std::fs::read_to_string(&path).map_err(|_| anyhow!("No leaderboard results yet. Run `ocadox bench mine` first."))?)?;
    let sub = submission(engine, &report)?;
    let stem = format!("share-{}-{}", sub["rows"][0]["category"].as_str().unwrap_or("x"), sub["at"]);
    let c = dir.join(format!("{stem}.csv"));
    let j = dir.join(format!("{stem}.json"));
    std::fs::create_dir_all(&dir)?;
    std::fs::write(&c, csv(&sub))?;
    std::fs::write(&j, serde_json::to_string_pretty(&sub)?)?;
    Ok(json!({"csv": c.to_string_lossy(), "json": j.to_string_lossy(), "submission": sub}))
}

pub async fn send(engine: &Engine, sub: &Value) -> Result<Value> {
    let url = engine.cfg.read().unwrap().leaderboard_url.clone();
    if url.trim().is_empty() {
        bail!("Set leaderboard_url in ocadox.config.json to the board you want to send to.");
    }
    crate::net::check(engine.offline.load(std::sync::atomic::Ordering::SeqCst), &url, "leaderboard")?;
    let r = reqwest::Client::new().post(format!("{}/submit", url.trim_end_matches('/'))).json(sub).timeout(std::time::Duration::from_secs(20)).send().await?;
    let ok = r.status().is_success();
    let body: Value = r.json().await.unwrap_or(json!({}));
    if !ok {
        bail!("The board refused it: {}", body["error"].as_str().unwrap_or("no reason given"));
    }
    Ok(body)
}

/// Check a submission before a board keeps it.
pub fn validate(v: &Value) -> Result<()> {
    let short = |x: &Value, max: usize| x.as_str().map(|s| !s.is_empty() && s.len() <= max).unwrap_or(false);
    if v["format"].as_u64() != Some(FORMAT) {
        bail!("unknown format");
    }
    if !short(&v["gpu"], 80) {
        bail!("gpu missing");
    }
    let rows = v["rows"].as_array().ok_or_else(|| anyhow!("rows missing"))?;
    if rows.is_empty() || rows.len() > 50 {
        bail!("between 1 and 50 rows");
    }
    for r in rows {
        if !short(&r["model"], 100) || !short(&r["category"], 30) {
            bail!("each row needs a model and category");
        }
        let s = r["score"].as_f64().ok_or_else(|| anyhow!("score missing"))?;
        if !(0.0..=100.0).contains(&s) {
            bail!("scores are 0 to 100");
        }
    }
    Ok(())
}

/// Every submission folded into one row per model and kind of work.
pub fn aggregate(subs: &[Value]) -> Vec<Value> {
    let mut by: BTreeMap<(String, String), (Vec<f64>, Vec<String>)> = BTreeMap::new();
    for s in subs {
        let gpu = s["gpu"].as_str().unwrap_or("").to_string();
        for r in s["rows"].as_array().into_iter().flatten() {
            let e = by.entry((r["category"].as_str().unwrap_or("").into(), r["model"].as_str().unwrap_or("").into())).or_default();
            e.0.push(r["score"].as_f64().unwrap_or(0.0));
            if !e.1.contains(&gpu) {
                e.1.push(gpu.clone());
            }
        }
    }
    let mut rows: Vec<Value> = by
        .into_iter()
        .map(|((cat, model), (mut scores, gpus))| {
            scores.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let median = scores[scores.len() / 2];
            json!({"category": cat, "model": model, "median": median, "runs": scores.len(), "gpus": gpus})
        })
        .collect();
    rows.sort_by(|a, b| a["category"].as_str().cmp(&b["category"].as_str()).then(b["median"].as_f64().partial_cmp(&a["median"].as_f64()).unwrap_or(std::cmp::Ordering::Equal)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_aggregates() {
        let good = json!({"format": 1, "gpu": "RTX 3090", "rows": [{"model": "qwen3:8b", "category": "code", "score": 70.0}]});
        assert!(validate(&good).is_ok());
        let mut bad = good.clone();
        bad["rows"][0]["score"] = json!(140);
        assert!(validate(&bad).is_err());
        let other = json!({"format": 1, "gpu": "RTX 4060", "rows": [{"model": "qwen3:8b", "category": "code", "score": 50.0}, {"model": "qwen3:8b", "category": "code", "score": 90.0}]});
        let agg = aggregate(&[good.clone(), other]);
        assert_eq!(agg.len(), 1);
        assert_eq!(agg[0]["median"], 70.0);
        assert_eq!(agg[0]["runs"], 3);
        assert_eq!(agg[0]["gpus"].as_array().unwrap().len(), 2);
        assert!(csv(&json!({"rows": [{"model": "a,b", "category": "code", "score": 1.0}]})).contains("\"a,b\",code,1,"));
    }
}
