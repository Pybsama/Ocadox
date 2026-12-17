//! Brain packs: a whole setup in one file you can share.
//!
//! A `.ocadoxpack` is a gzipped tar holding `pack.json` and any files:
//!   - the model lineup (backends are matched by kind on import)
//!   - routing mode, rules and pins
//!   - the skill scores your own leaderboard measured
//!   - lessons and slash commands
//!   - the design brief and its reference images
//!   - night-shift adapters (GGUF), recreated in your Ollama on import
//!
//! Import shows what's inside first. Nothing replaces what you have: models
//! you already have are skipped, scores are only added where you have none,
//! lessons and commands are added alongside yours.

use crate::engine::Engine;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const FORMAT: u64 = 1;

#[derive(Default, Clone, Copy)]
pub struct Parts {
    pub lineup: bool,
    pub scores: bool,
    pub lessons: bool,
    pub commands: bool,
    pub design: bool,
    pub adapters: bool,
}

impl Parts {
    pub fn all() -> Self {
        Self { lineup: true, scores: true, lessons: true, commands: true, design: true, adapters: true }
    }
    pub fn from_json(v: &Value) -> Self {
        let b = |k: &str| v[k].as_bool().unwrap_or(true);
        Self { lineup: b("lineup"), scores: b("scores"), lessons: b("lessons"), commands: b("commands"), design: b("design"), adapters: b("adapters") }
    }
}

fn add_bytes<W: std::io::Write>(tar: &mut tar::Builder<W>, name: &str, bytes: &[u8]) -> Result<()> {
    let mut h = tar::Header::new_gnu();
    h.set_size(bytes.len() as u64);
    h.set_mode(0o644);
    h.set_mtime(crate::now_secs() as u64);
    h.set_cksum();
    tar.append_data(&mut h, name, bytes)?;
    Ok(())
}

fn safe(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect();
    s.trim_matches('-').chars().take(60).collect()
}

/// Write a pack; returns its path and a summary.
pub fn export(engine: &Engine, name: &str, description: &str, parts: Parts) -> Result<Value> {
    let cfg = engine.cfg.read().unwrap().clone();
    let state = cfg.state_dir();
    let name = if name.trim().is_empty() { "my-ocadox-setup".to_string() } else { name.trim().to_string() };
    let dir = PathBuf::from(&cfg.workspace);
    let out = dir.join(format!("{}.ocadoxpack", safe(&name)));
    let file = std::fs::File::create(&out).with_context(|| format!("couldn't create {}", out.display()))?;
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(file, flate2::Compression::default()));
    let mut manifest = json!({"format": FORMAT, "name": name, "description": description, "created": crate::now_secs(), "ocadox": env!("CARGO_PKG_VERSION")});
    let mut counts = json!({});

    if parts.lineup {
        let kind_of = |b: &str| cfg.backends.iter().find(|x| x.id == b).map(|x| x.kind.clone()).unwrap_or_default();
        let models: Vec<Value> = cfg
            .models
            .iter()
            .filter(|m| kind_of(&m.backend) != "mock" || engine.demo)
            .map(|m| {
                let mut v = serde_json::to_value(m).unwrap_or_default();
                v["backend_kind"] = json!(kind_of(&m.backend));
                if let Some(o) = v.as_object_mut() {
                    // Paths on your disk mean nothing elsewhere.
                    o.remove("gguf");
                    o.remove("draft");
                    o.remove("adapter_file");
                }
                v
            })
            .collect();
        counts["models"] = json!(models.len());
        manifest["models"] = json!(models);
        manifest["routing"] = json!({"mode": cfg.routing, "rules": cfg.rules, "pins": cfg.pins});
    }
    if parts.scores {
        let s: Value = std::fs::read_to_string(state.join("scores.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}));
        counts["scores"] = json!(s.as_object().map(|o| o.len()).unwrap_or(0));
        manifest["scores"] = s;
    }
    if parts.lessons {
        let l = crate::context::lessons(engine);
        counts["lessons"] = json!(l.len());
        manifest["lessons"] = json!(l);
    }
    if parts.commands {
        let mine: Vec<Value> = crate::hooks::commands(engine).into_iter().filter(|c| c.source != "built in").map(|c| json!({"name": c.name, "mode": c.mode, "template": c.template})).collect();
        counts["commands"] = json!(mine.len());
        manifest["commands"] = json!(mine);
    }
    if parts.design {
        if let Some(b) = crate::design::brief(engine) {
            manifest["design"] = json!(b);
            counts["design"] = json!(true);
        }
        let imgs = crate::design::images(engine);
        for (n, bytes) in &imgs {
            add_bytes(&mut tar, &format!("design/{n}"), bytes)?;
        }
        counts["design_images"] = json!(imgs.len());
    }
    if parts.adapters {
        let mut list = vec![];
        for m in cfg.models.iter().filter(|m| m.trained_from.is_some()) {
            let Some(f) = m.adapter_file.as_ref().filter(|f| Path::new(f).is_file()) else { continue };
            let base = cfg.model(m.trained_from.as_deref().unwrap_or("")).map(|b| b.model.clone()).unwrap_or_default();
            let entry = format!("adapters/{}.gguf", safe(&m.id));
            let mut f = std::fs::File::open(f)?;
            tar.append_file(&entry, &mut f)?;
            list.push(json!({"id": m.id, "base_model": base, "base_id": m.trained_from, "file": entry}));
        }
        counts["adapters"] = json!(list.len());
        manifest["adapters"] = json!(list);
    }
    manifest["contents"] = counts.clone();
    add_bytes(&mut tar, "pack.json", serde_json::to_string_pretty(&manifest)?.as_bytes())?;
    tar.into_inner()?.finish()?;
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    Ok(json!({"path": out.to_string_lossy(), "bytes": size, "contents": counts}))
}

/// A pack's files: name inside the pack, and bytes.
pub type Files = Vec<(String, Vec<u8>)>;

/// Read a pack: the manifest and its files.
pub fn open(path: &Path) -> Result<(Value, Files)> {
    let f = std::fs::File::open(path).with_context(|| format!("couldn't open {}", path.display()))?;
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(f));
    let mut manifest = None;
    let mut files = vec![];
    for e in ar.entries().map_err(|_| anyhow!("That isn't a brain pack."))? {
        let mut e = e?;
        let name = e.path()?.to_string_lossy().to_string();
        if name.contains("..") || name.starts_with('/') {
            continue;
        }
        let mut buf = vec![];
        e.read_to_end(&mut buf)?;
        if name == "pack.json" {
            manifest = Some(serde_json::from_slice::<Value>(&buf)?);
        } else {
            files.push((name, buf));
        }
    }
    let m = manifest.ok_or_else(|| anyhow!("That file has no pack.json, so it isn't a brain pack."))?;
    if m["format"].as_u64().unwrap_or(0) > FORMAT {
        bail!("This pack was made by a newer Ocadox. Update Ocadox to import it.");
    }
    Ok((m, files))
}

/// What's inside, for the app to show before importing.
pub fn preview(path: &Path) -> Result<Value> {
    let (m, files) = open(path)?;
    Ok(json!({
        "name": m["name"], "description": m["description"], "ocadox": if m["ocadox"].is_null() { m["lobe"].clone() } else { m["ocadox"].clone() }, "contents": m["contents"],
        "models": m["models"].as_array().map(|a| a.iter().map(|x| json!({"id": x["id"], "model": x["model"], "skills": x["skills"]})).collect::<Vec<_>>()),
        "lessons": m["lessons"], "commands": m["commands"].as_array().map(|a| a.iter().map(|c| c["name"].clone()).collect::<Vec<_>>()),
        "bytes": files.iter().map(|f| f.1.len()).sum::<usize>(),
    }))
}

/// Bring a pack's parts into this setup.
pub async fn import(engine: &Arc<Engine>, path: &Path, parts: Parts) -> Result<Value> {
    let (m, files) = open(path)?;
    let state = engine.cfg.read().unwrap().state_dir();
    let mut report = json!({});

    if parts.lineup {
        let cfg_path = engine.cfg.read().unwrap().path.clone().filter(|p| p.is_file()).ok_or_else(|| anyhow!("Run the setup first, so there's an ocadox.config.json to add the models to."))?;
        let workspace = engine.cfg.read().unwrap().workspace.clone();
        let mut raw: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path)?)?;
        let backends: Vec<(String, String)> = raw["backends"].as_array().into_iter().flatten().filter_map(|b| Some((b["id"].as_str()?.to_string(), b["kind"].as_str()?.to_string()))).collect();
        let have: Vec<String> = raw["models"].as_array().into_iter().flatten().filter_map(|x| x["id"].as_str().map(String::from)).collect();
        let mut added = vec![];
        let mut skipped = vec![];
        for mut x in m["models"].as_array().cloned().unwrap_or_default() {
            let id = x["id"].as_str().unwrap_or("").to_string();
            let kind = x["backend_kind"].as_str().unwrap_or("ollama").to_string();
            let Some(b) = backends.iter().find(|(_, k)| *k == kind).map(|b| b.0.clone()) else {
                skipped.push(format!("{id} (needs a {kind} backend)"));
                continue;
            };
            if have.contains(&id) || x["trained_from"].is_string() {
                continue; // adapters come in below, with their files
            }
            x["backend"] = json!(b);
            x.as_object_mut().map(|o| o.remove("backend_kind"));
            added.push(id);
            if let Some(a) = raw["models"].as_array_mut() {
                a.push(x);
            }
        }
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&raw)? + "\n")?;
        engine.reload(crate::Config::load(&cfg_path, Some(&workspace))?);
        engine.refresh_availability().await;
        report["models_added"] = json!(added);
        report["models_skipped"] = json!(skipped);
    }
    if parts.scores {
        let p = state.join("scores.json");
        let mut mine: serde_json::Map<String, Value> = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let mut n = 0;
        for (k, v) in m["scores"].as_object().cloned().unwrap_or_default() {
            if !mine.contains_key(&k) {
                mine.insert(k, v);
                n += 1;
            }
        }
        std::fs::write(&p, serde_json::to_string_pretty(&Value::Object(mine))?)?;
        report["scores_added"] = json!(n);
    }
    if parts.lessons {
        let mut n = 0;
        for l in m["lessons"].as_array().into_iter().flatten().filter_map(|l| l.as_str()) {
            if crate::context::add_lesson(engine, l).is_ok() {
                n += 1;
            }
        }
        report["lessons_added"] = json!(n);
    }
    if parts.commands {
        let dir = state.join("commands");
        std::fs::create_dir_all(&dir)?;
        let mut added = vec![];
        for c in m["commands"].as_array().into_iter().flatten() {
            let name = safe(c["name"].as_str().unwrap_or(""));
            if name.is_empty() || dir.join(format!("{name}.md")).exists() {
                continue;
            }
            let mode = if c["mode"] == "ask" { "mode: ask\n" } else { "" };
            std::fs::write(dir.join(format!("{name}.md")), format!("{mode}{}\n", c["template"].as_str().unwrap_or("")))?;
            added.push(name);
        }
        report["commands_added"] = json!(added);
    }
    if parts.design {
        if crate::design::brief(engine).is_none() {
            if let Some(b) = m["design"].as_str() {
                crate::design::save(engine, b)?;
                report["design"] = json!("added");
            }
        } else if m["design"].is_string() {
            report["design"] = json!("kept yours");
        }
        let mut n = 0;
        for (name, bytes) in files.iter().filter(|f| f.0.starts_with("design/")) {
            let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
            if crate::design::add_image(engine, name.trim_start_matches("design/"), &b64).is_ok() {
                n += 1;
            }
        }
        report["design_images"] = json!(n);
    }
    if parts.adapters {
        let mut made = vec![];
        let mut notes = vec![];
        let dir = state.join("adapters");
        for a in m["adapters"].as_array().cloned().unwrap_or_default() {
            let id = a["id"].as_str().unwrap_or("").to_string();
            let Some((_, bytes)) = files.iter().find(|f| Some(f.0.as_str()) == a["file"].as_str()) else { continue };
            let base_id = a["base_id"].as_str().unwrap_or("");
            let Ok(base) = engine.model(base_id) else {
                notes.push(format!("{id}: you don't have its base model {base_id}"));
                continue;
            };
            std::fs::create_dir_all(&dir)?;
            let gguf = dir.join(format!("{}.gguf", safe(&id)));
            std::fs::write(&gguf, bytes)?;
            let kind = engine.cfg.read().unwrap().backends.iter().find(|b| b.id == base.backend).map(|b| b.kind.clone()).unwrap_or_default();
            let tag = format!("ocadox-{}", safe(&id).to_lowercase());
            if kind == "ollama" {
                let modelfile = dir.join(format!("{}.Modelfile", safe(&id)));
                std::fs::write(&modelfile, format!("FROM {}\nADAPTER {}\n", base.model, gguf.display()))?;
                let r = crate::proc::run_str(&["ollama", "create", &tag, "-f", &modelfile.to_string_lossy()], None, 1800).await;
                if r.code != 0 {
                    notes.push(format!("{id}: ollama create failed: {}", r.err.lines().last().unwrap_or("")));
                    continue;
                }
            } else if kind != "mock" {
                notes.push(format!("{id}: saved to {} (add it to llama-server with --lora)", gguf.display()));
                continue;
            }
            let mut spec = base.clone();
            spec.id = id.clone();
            spec.model = tag;
            spec.trained_from = Some(base.id.clone());
            spec.train = None;
            spec.resident = false;
            spec.adapter_file = Some(gguf.to_string_lossy().into());
            engine.add_model(spec.clone());
            engine.persist_model(&spec);
            made.push(id);
        }
        report["adapters_added"] = json!(made);
        report["adapter_notes"] = json!(notes);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names() {
        assert_eq!(safe("My Laravel / 3090 pack"), "My-Laravel---3090-pack");
        assert!(!safe("../../x").contains('/'));
    }
}
