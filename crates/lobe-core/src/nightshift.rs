//! The night shift: lobes that get better overnight, and prove it.
//!
//! While nobody is using the GPU (inside the time window you set), for each
//! model that has `"train": {"hf_base": ...}` in the config:
//!
//!   1. Gather verified examples: step transcripts whose work survived — your
//!      checks passed, you merged it, or it won a tournament — and that you
//!      didn't undo or throw away. Losing tournament attempts become "rejected"
//!      examples next to the winners.
//!   2. Train a LoRA adapter on them (scripts/train_lora.py by default).
//!   3. Convert it and register it with Ollama as a new model built on the
//!      same base ("FROM <base> / ADAPTER <file>").
//!   4. Replay your recent tasks with the current model and the new one.
//!   5. Keep the new one only if it scores higher. Otherwise it's turned off
//!      and the report says by how much it lost.

use crate::config::ModelSpec;
use crate::engine::Engine;
use crate::proc;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Positive and negative signals per (run, step).
fn verdicts(engine: &Engine) -> HashMap<(String, String), (bool, bool)> {
    let mut v: HashMap<(String, String), (bool, bool)> = HashMap::new(); // (good, bad)
    for o in engine.ledger.read_jsonl("outcomes.jsonl") {
        let key = (o["run"].as_str().unwrap_or("").to_string(), o["step"].as_str().unwrap_or("").to_string());
        let e = v.entry(key).or_insert((false, false));
        match o["outcome"].as_str().unwrap_or("") {
            "merged" | "check_pass" | "tournament_win" => e.0 = true,
            "discarded" | "undone" | "tournament_loss" | "step_failed" => e.1 = true,
            _ => {}
        }
    }
    v
}

fn text_only(messages: &Value) -> Vec<Value> {
    messages
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            let content = match &m["content"] {
                Value::String(s) => s.clone(),
                Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
                other => other.to_string(),
            };
            json!({"role": m["role"], "content": content})
        })
        .collect()
}

/// Write training files for a skill. Returns (sft examples, preference pairs).
pub fn export(engine: &Engine, skill: &str, out_dir: &Path) -> Result<(usize, usize)> {
    std::fs::create_dir_all(out_dir)?;
    let verdict = verdicts(engine);
    let tdir = engine.ledger.dir().join("transcripts");
    let mut sft = String::new();
    let mut n_sft = 0;
    let mut by_step: BTreeMap<(String, String), Vec<(bool, Value)>> = BTreeMap::new(); // tournament groups
    for run in std::fs::read_dir(&tdir).into_iter().flatten().flatten() {
        let run_id = run.file_name().to_string_lossy().into_owned();
        for f in std::fs::read_dir(run.path()).into_iter().flatten().flatten() {
            let Ok(t) = serde_json::from_str::<Value>(&std::fs::read_to_string(f.path()).unwrap_or_default()) else { continue };
            if t["kind"] != skill || t["ok"] != true {
                continue;
            }
            let step = t["step"].as_str().unwrap_or("").to_string();
            let (good, bad) = verdict.get(&(run_id.clone(), step.clone())).copied().unwrap_or((false, false));
            let msgs = text_only(&t["messages"]);
            if msgs.len() < 3 {
                continue;
            }
            // Tournament entrants are "<step>-t<n>": group them for preference pairs.
            if let Some((base, _)) = step.rsplit_once("-t").filter(|(_, n)| n.chars().all(|c| c.is_ascii_digit())) {
                by_step.entry((run_id.clone(), base.to_string())).or_default().push((good && !bad, json!(msgs)));
            }
            if good && !bad {
                sft.push_str(&json!({"messages": msgs}).to_string());
                sft.push('\n');
                n_sft += 1;
            }
        }
    }
    let mut pairs = String::new();
    let mut n_pairs = 0;
    for (_, entries) in by_step {
        let winners: Vec<&Value> = entries.iter().filter(|e| e.0).map(|e| &e.1).collect();
        let losers: Vec<&Value> = entries.iter().filter(|e| !e.0).map(|e| &e.1).collect();
        for w in &winners {
            for l in &losers {
                let prompt: Vec<Value> = w.as_array().unwrap().iter().take(2).cloned().collect();
                let first_reply = |m: &Value| m.as_array().unwrap().iter().find(|x| x["role"] == "assistant").map(|x| x["content"].clone()).unwrap_or(Value::Null);
                pairs.push_str(&json!({"prompt": prompt, "chosen": first_reply(w), "rejected": first_reply(l)}).to_string());
                pairs.push('\n');
                n_pairs += 1;
            }
        }
    }
    std::fs::write(out_dir.join("train.jsonl"), sft)?;
    std::fs::write(out_dir.join("pairs.jsonl"), pairs)?;
    Ok((n_sft, n_pairs))
}

fn fill(template: &str, vars: &[(&str, String)]) -> Vec<String> {
    // Split first, then fill, so paths with spaces stay one argument.
    template
        .split_whitespace()
        .map(|part| {
            let mut s = part.to_string();
            for (k, v) in vars {
                s = s.replace(&format!("{{{k}}}"), v);
            }
            s
        })
        .collect()
}

pub struct Shift<'a> {
    pub engine: &'a Arc<Engine>,
    pub dir: PathBuf,
    log: std::sync::Mutex<String>,
}

impl<'a> Shift<'a> {
    fn say(&self, text: impl Into<String>) {
        let t = text.into();
        self.log.lock().unwrap().push_str(&format!("{t}\n"));
        let _ = std::fs::write(self.dir.join("log.txt"), &*self.log.lock().unwrap());
        self.engine.bus.emit(json!({"type": "night", "state": "progress", "text": t}));
    }

    async fn sh(&self, argv: Vec<String>, cwd: &str, secs: u64) -> Result<String> {
        self.say(format!("$ {}", argv.join(" ")));
        let r = proc::run(&argv, Some(cwd), Duration::from_secs(secs)).await;
        let tail: String = format!("{}{}", r.out, r.err).lines().rev().take(15).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        if !tail.is_empty() {
            self.say(tail.clone());
        }
        if r.code != 0 {
            bail!("`{}` failed (exit {}).", argv.first().cloned().unwrap_or_default(), r.code);
        }
        Ok(r.out)
    }
}

/// Run the night shift once, now. Returns a report for each trainable model.
pub async fn run_once(engine: &Arc<Engine>) -> Result<Value> {
    let cfg = engine.cfg.read().unwrap().clone();
    let night = cfg.night.clone();
    let stamp = crate::now_secs() as u64;
    let dir = cfg.state_dir().join("night").join(stamp.to_string());
    std::fs::create_dir_all(&dir)?;
    let shift = Shift { engine, dir: dir.clone(), log: Default::default() };
    let trainable: Vec<ModelSpec> = cfg.models.iter().filter(|m| m.train.is_some() && m.enabled && m.trained_from.is_none()).cloned().collect();
    if trainable.is_empty() {
        bail!("No model has a \"train\" section. Add \"train\": {{\"hf_base\": \"<Hugging Face id>\"}} to a model you want improved.");
    }
    let ws = cfg.workspace.clone();
    let mut reports = vec![];
    for base in trainable {
        let tspec = base.train.clone().unwrap();
        let skill = tspec.skills.first().cloned().unwrap_or_else(|| base.skills.iter().max_by(|a, b| a.1.partial_cmp(b.1).unwrap()).map(|x| x.0.clone()).unwrap_or_else(|| "code".into()));
        shift.say(format!("== {} ({skill}) ==", base.id));
        let data_dir = dir.join(format!("{}-{skill}", base.id));
        let (n, pairs) = export(engine, &skill, &data_dir)?;
        shift.say(format!("{n} verified {skill} examples, {pairs} tournament pairs."));
        if n < night.min_examples {
            let r = json!({"model": base.id, "skill": skill, "examples": n, "result": "skipped", "why": format!("Needs at least {} verified examples; has {n}. Keep using Lobe and they'll add up.", night.min_examples)});
            shift.say(r["why"].as_str().unwrap().to_string());
            reports.push(r);
            continue;
        }
        let job = Job { base: &base, skill: &skill, hf_base: &tspec.hf_base, data_dir: &data_dir, examples: n, ws: &ws };
        let r = train_and_gate(&shift, engine, &job).await;
        let report = match r {
            Ok(v) => v,
            Err(e) => {
                shift.say(format!("Stopped: {e}"));
                json!({"model": base.id, "skill": skill, "examples": n, "result": "error", "why": e.to_string()})
            }
        };
        reports.push(report);
    }
    let summary = json!({"at": stamp, "dir": dir, "reports": reports});
    let hist = cfg.state_dir().join("night.json");
    let mut all: Vec<Value> = std::fs::read_to_string(&hist).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    all.push(summary.clone());
    std::fs::write(&hist, serde_json::to_string_pretty(&all)?)?;
    Ok(summary)
}

/// One model's training job.
struct Job<'a> {
    base: &'a ModelSpec,
    skill: &'a str,
    hf_base: &'a str,
    data_dir: &'a Path,
    examples: usize,
    ws: &'a str,
}

async fn train_and_gate(shift: &Shift<'_>, engine: &Arc<Engine>, job: &Job<'_>) -> Result<Value> {
    let Job { base, skill, hf_base, data_dir, examples: n, ws } = *job;
    let night = engine.cfg.read().unwrap().night.clone();
    let adapter_dir = data_dir.join("adapter");
    let gguf = data_dir.join("adapter.gguf");
    let d = |p: &Path| p.to_string_lossy().into_owned();

    // Free the GPU for training.
    for id in engine.scheduler.resident().keys() {
        let _ = engine.scheduler.unload(id).await;
    }
    shift.sh(fill(&night.train_command, &[("base", hf_base.into()), ("data", d(&data_dir.join("train.jsonl"))), ("out", d(&adapter_dir)), ("skill", skill.into())]), ws, 6 * 3600).await?;
    shift.sh(fill(&night.convert_command, &[("adapter", d(&adapter_dir)), ("base", hf_base.into()), ("out", d(&gguf))]), ws, 3600).await?;

    // Register the adapter with the backend as a new model.
    let backend = engine.cfg.read().unwrap().backends.iter().find(|b| b.id == base.backend).cloned().ok_or_else(|| anyhow!("backend missing"))?;
    if backend.kind != "ollama" && backend.kind != "mock" {
        bail!("Adapters are registered automatically only for Ollama models. For llama.cpp, add {} to llama-server with --lora and list it under the model's \"adapters\".", d(&gguf));
    }
    let gen = engine.cfg.read().unwrap().models.iter().filter(|m| m.trained_from.as_deref() == Some(base.id.as_str())).count() + 1;
    let new_id = format!("{}-night{gen}", base.id);
    let new_tag = format!("lobe-{}-night{gen}", base.id.replace(['.', ':'], "-"));
    if backend.kind == "ollama" {
        let modelfile = data_dir.join("Modelfile");
        std::fs::write(&modelfile, format!("FROM {}\nADAPTER {}\n", base.model, d(&gguf)))?;
        shift.sh(vec!["ollama".into(), "create".into(), new_tag.clone(), "-f".into(), d(&modelfile)], ws, 1800).await?;
    }
    let mut cand = base.clone();
    cand.id = new_id.clone();
    cand.model = new_tag.clone();
    cand.trained_from = Some(base.id.clone());
    cand.adapter_file = Some(d(&gguf));
    cand.train = None;
    cand.resident = false;
    cand.enabled = true;
    engine.add_model(cand.clone());
    let _ = engine.refresh_availability().await;

    // The gate: same tasks, current model vs new one.
    shift.say(format!("Benchmarking {} against {new_id} on your last {} tasks…", base.id, night.bench_tasks));
    let bus = engine.bus.clone();
    let report = crate::bench::mine(engine, skill, &[base.id.clone(), new_id.clone()], night.bench_tasks, |m, i, r| {
        bus.emit(json!({"type": "night", "state": "progress", "text": format!("  {m} task {}: {}", i + 1, r["state"].as_str().unwrap_or(""))}));
    })
    .await?;
    let score_of = |id: &str| report["models"].as_array().into_iter().flatten().find(|r| r["model"] == id).and_then(|r| r["score"].as_f64()).unwrap_or(0.0);
    let (old, new) = (score_of(&base.id), score_of(&new_id));
    let promoted = new > old;
    if promoted {
        crate::bench::apply(engine, &report)?;
        engine.persist_model(&cand);
        shift.say(format!("Promoted {new_id}: {new:.1} vs {old:.1} on your tasks. Routing now prefers it for {skill}."));
    } else {
        engine.remove_model(&new_id);
        shift.say(format!(
            "Kept {}: the new adapter scored {new:.1} vs {old:.1}, so it's not in your lineup. Its files stay in {}{}.",
            base.id,
            d(data_dir),
            if backend.kind == "ollama" { format!("; remove it from Ollama with `ollama rm {new_tag}`") } else { String::new() }
        ));
    }
    Ok(json!({"model": base.id, "skill": skill, "examples": n, "candidate": new_id, "old_score": old, "new_score": new, "result": if promoted { "promoted" } else { "kept" }}))
}

/// Local "HH:MM", from the OS so time zones are right without a date library.
pub async fn local_hhmm() -> Option<String> {
    let r = if cfg!(windows) {
        proc::run_str(&["powershell", "-NoProfile", "-Command", "Get-Date -Format HH:mm"], None, 10).await
    } else {
        proc::run_str(&["date", "+%H:%M"], None, 5).await
    };
    let s = r.out.trim().to_string();
    (s.len() == 5).then_some(s)
}

pub fn in_window(now: &str, start: &str, end: &str) -> bool {
    if start <= end {
        now >= start && now < end
    } else {
        now >= start || now < end // window crosses midnight
    }
}

/// Background loop: once per night, inside the window, when nothing else is running.
pub fn schedule(engine: Arc<Engine>) {
    tokio::spawn(async move {
        let mut last_run: f64 = 0.0;
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let night = engine.cfg.read().unwrap().night.clone();
            if !night.enabled {
                continue;
            }
            let Some(now) = local_hhmm().await else { continue };
            // Once per window: skip if a shift ran in the last 12 hours.
            if !in_window(&now, &night.start, &night.end) || crate::now_secs() - last_run < 12.0 * 3600.0 {
                continue;
            }
            let busy = engine.runs.lock().unwrap().iter().any(|r| r.active()) || engine.job.lock().unwrap().is_some();
            if busy {
                continue;
            }
            last_run = crate::now_secs();
            if engine.begin_job("night shift").is_err() {
                continue;
            }
            engine.bus.emit(json!({"type": "night", "state": "running"}));
            let r = run_once(&engine).await;
            *engine.job.lock().unwrap() = None;
            match r {
                Ok(s) => engine.bus.emit(json!({"type": "night", "state": "done", "summary": s})),
                Err(e) => engine.bus.emit(json!({"type": "night", "state": "failed", "error": e.to_string()})),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_cross_midnight() {
        assert!(in_window("02:00", "01:00", "06:00"));
        assert!(!in_window("07:00", "01:00", "06:00"));
        assert!(in_window("23:30", "23:00", "05:00"));
        assert!(in_window("04:59", "23:00", "05:00"));
        assert!(!in_window("12:00", "23:00", "05:00"));
    }
    #[test]
    fn fills_commands_without_splitting_paths() {
        let v = fill("python train.py --data {data}", &[("data", "/a b/c.jsonl".into())]);
        assert_eq!(v, vec!["python", "train.py", "--data", "/a b/c.jsonl"]);
    }
}
