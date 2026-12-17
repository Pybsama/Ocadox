//! Imports benchmark results into .ocadox/scores.json so routing uses measured
//! skill instead of guesses.
//!
//! Accepted input (JSON or CSV), one row per model per category:
//!   [{"model": "coder-24b", "category": "coding", "score": 81.5, "tok_s": 38}, ...]
//!   {"coder-24b": {"coding": 81.5, "math": 60}}
//!   model,category,score,tok_s
//!
//! Category names map to skills (coding → code, reasoning → reason, ...).
//! Scores between 0 and 1 are treated as fractions. If your LocalBench export
//! uses other field names, add them to FIELD_ALIASES.

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const CATEGORY_MAP: &[(&str, &str)] = &[
    ("code", "code"), ("coding", "code"), ("humaneval", "code"), ("mbpp", "code"), ("swe", "code"), ("programming", "code"),
    ("reason", "reason"), ("reasoning", "reason"), ("math", "reason"), ("logic", "reason"), ("debug", "reason"),
    ("plan", "plan"), ("planning", "plan"), ("agentic", "plan"), ("tool_use", "plan"), ("tools", "plan"), ("function_calling", "plan"),
    ("vision", "vision"), ("vqa", "vision"), ("image", "vision"), ("multimodal", "vision"),
    ("fast", "fast"), ("summary", "fast"), ("summarization", "fast"), ("docs", "fast"),
    ("writing", "write"), ("creative", "write"), ("creative_writing", "write"), ("story", "write"),
];

const FIELD_ALIASES: &[(&str, &[&str])] = &[
    ("model", &["model", "model_id", "name", "model_name"]),
    ("category", &["category", "task", "suite", "benchmark", "skill"]),
    ("score", &["score", "pass_rate", "accuracy", "pass@1", "result"]),
    ("tok_s", &["tok_s", "tokens_per_second", "tps", "speed"]),
];

pub struct Imported {
    pub scores: Value,
    pub unmapped: Vec<String>,
    pub rows: usize,
}

fn field(row: &Map<String, Value>, name: &str) -> Option<Value> {
    let aliases = FIELD_ALIASES.iter().find(|(n, _)| *n == name).map(|(_, a)| *a).unwrap_or(&[]);
    aliases.iter().find_map(|k| row.get(*k).filter(|v| !v.is_null() && v.as_str() != Some("")).cloned())
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

pub fn import(file: &Path, state_dir: &Path) -> Result<Imported> {
    let raw = std::fs::read_to_string(file).with_context(|| format!("couldn't read {}", file.display()))?;
    let rows = read_rows(&raw);
    let scores_file = state_dir.join("scores.json");
    let mut scores: Map<String, Value> = std::fs::read_to_string(&scores_file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let mut unmapped = BTreeSet::new();
    let mut sums: BTreeMap<String, BTreeMap<&str, Vec<f64>>> = BTreeMap::new();
    for row in &rows {
        let (Some(model), Some(score)) = (field(row, "model"), field(row, "score").as_ref().and_then(num)) else { continue };
        let model = model.as_str().map(String::from).unwrap_or_else(|| model.to_string());
        let cat = field(row, "category").and_then(|v| v.as_str().map(str::to_lowercase)).unwrap_or_default();
        if let Some(t) = field(row, "tok_s").as_ref().and_then(num) {
            scores.entry(model.clone()).or_insert_with(|| json!({}))["tok_s"] = json!(t);
        }
        let skill = CATEGORY_MAP
            .iter()
            .find(|(k, _)| *k == cat)
            .or_else(|| CATEGORY_MAP.iter().find(|(k, _)| !cat.is_empty() && cat.contains(k)))
            .map(|(_, v)| *v);
        let Some(skill) = skill else {
            unmapped.insert(cat);
            continue;
        };
        let s = if score <= 1.0 { score * 100.0 } else { score };
        sums.entry(model).or_default().entry(skill).or_default().push(s);
    }
    for (model, skills) in sums {
        let e = scores.entry(model).or_insert_with(|| json!({}));
        for (skill, vals) in skills {
            let avg = (vals.iter().sum::<f64>() / vals.len() as f64 * 10.0).round() / 10.0;
            if !e["skills"].is_object() {
                e["skills"] = json!({});
            }
            e["skills"][skill] = json!(avg);
        }
    }
    let scores = Value::Object(scores);
    std::fs::write(&scores_file, serde_json::to_string_pretty(&scores)?)?;
    Ok(Imported { scores, unmapped: unmapped.into_iter().collect(), rows: rows.len() })
}

fn read_rows(raw: &str) -> Vec<Map<String, Value>> {
    if let Ok(j) = serde_json::from_str::<Value>(raw) {
        let rows = j.get("results").cloned().unwrap_or(j);
        return match rows {
            Value::Array(a) => a.into_iter().filter_map(|r| r.as_object().cloned()).collect(),
            Value::Object(o) => o
                .into_iter()
                .flat_map(|(model, cats)| {
                    cats.as_object()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(move |(cat, score)| {
                            let mut m = Map::new();
                            m.insert("model".into(), json!(model));
                            m.insert("category".into(), json!(cat));
                            m.insert("score".into(), score);
                            m
                        })
                        .collect::<Vec<_>>()
                })
                .collect(),
            _ => vec![],
        };
    }
    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(head) = lines.next() else { return vec![] };
    let head: Vec<String> = head.split(',').map(|s| s.trim().trim_matches('"').to_string()).collect();
    lines
        .map(|l| {
            let cells: Vec<&str> = l.split(',').map(|s| s.trim().trim_matches('"')).collect();
            head.iter().enumerate().map(|(i, h)| (h.clone(), json!(cells.get(i).copied().unwrap_or("")))).collect()
        })
        .collect()
}
