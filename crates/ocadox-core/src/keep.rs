//! Keep models loaded: on one GPU, switching models costs seconds each time,
//! so Ocadox can pick a set of models that fits in VRAM together, load them
//! once and never unload them. The brain then prefers those models unless
//! another one is clearly better, and gets them back after images, video or
//! audio borrowed the GPU.

use crate::engine::Engine;
use anyhow::{bail, Result};
use serde_json::{json, Value};

/// A model that isn't loaded must beat a kept one by this much to be used.
pub const SWITCH_MARGIN: f64 = 10.0;
/// Left free for the desktop, browser and spikes.
const HEADROOM_GB: f64 = 0.8;
const SKILLS: &[&str] = &["code", "plan", "reason", "write", "fast", "vision"];
/// How much each skill matters when choosing what to keep.
fn weight(skill: &str) -> f64 {
    match skill {
        "code" => 1.0,
        "plan" | "reason" => 0.6,
        "fast" => 0.5,
        "write" => 0.4,
        _ => 0.3,
    }
}

/// The best set of models to keep loaded together: the strongest coder that
/// fits, then whatever adds the most for its size, until VRAM is full.
pub fn plan(engine: &Engine) -> Value {
    let budget = engine.scheduler.budget_on("local") - HEADROOM_GB;
    let cfg = engine.cfg.read().unwrap().clone();
    let cands: Vec<(String, f64, std::collections::BTreeMap<String, f64>)> = cfg
        .models
        .iter()
        .filter(|m| engine.router.usable(&m.id) && engine.scheduler.machine_of(&m.id) == "local")
        .map(|m| (m.id.clone(), crate::hw::vram::estimate(m, None).total, m.skills.clone()))
        .filter(|(_, gb, _)| *gb <= budget)
        .collect();
    let score = |s: &std::collections::BTreeMap<String, f64>, k: &str| s.get(k).copied().unwrap_or(0.0);
    let mut keep: Vec<&(String, f64, _)> = vec![];
    let mut best = std::collections::BTreeMap::<&str, f64>::new();
    let mut used = 0.0;
    // First: the best coder (the work that matters most).
    if let Some(first) = cands.iter().max_by(|a, b| score(&a.2, "code").total_cmp(&score(&b.2, "code")).then(b.1.total_cmp(&a.1))) {
        keep.push(first);
        used += first.1;
        for k in SKILLS {
            best.insert(k, score(&first.2, k));
        }
    }
    // Then: the most added skill per GB, while it fits.
    loop {
        let add = cands
            .iter()
            .filter(|c| !keep.iter().any(|k| k.0 == c.0) && used + c.1 <= budget)
            .map(|c| {
                let gain: f64 = SKILLS.iter().map(|k| (score(&c.2, k) - best[k]).max(0.0) * weight(k)).sum();
                (c, gain, gain / c.1.max(0.5))
            })
            .filter(|(_, gain, _)| *gain >= 3.0)
            .max_by(|a, b| a.2.total_cmp(&b.2));
        let Some((c, _, _)) = add else { break };
        keep.push(c);
        used += c.1;
        for k in SKILLS {
            let v = score(&c.2, k);
            if v > best[k] {
                best.insert(k, v);
            }
        }
    }
    let ids: Vec<&str> = keep.iter().map(|k| k.0.as_str()).collect();
    json!({
        "keep": keep.iter().map(|k| json!({"id": k.0, "gb": (k.1 * 10.0).round() / 10.0})).collect::<Vec<_>>(),
        "gb": (used * 10.0).round() / 10.0,
        "budget": (budget * 10.0).round() / 10.0,
        "others": cands.iter().filter(|c| !ids.contains(&c.0.as_str())).map(|c| c.0.clone()).collect::<Vec<_>>(),
        "now": cfg.models.iter().filter(|m| m.resident).map(|m| m.id.clone()).collect::<Vec<_>>(),
    })
}

/// Keep exactly these models loaded (none: stop keeping any). Saves it,
/// unloads the others and loads these.
pub async fn apply(engine: &Engine, ids: &[String]) -> Result<Value> {
    let budget = engine.scheduler.budget_on("local") - HEADROOM_GB;
    let mut total = 0.0;
    let mut kept = vec![];
    {
        let cfg = engine.cfg.read().unwrap();
        for id in ids {
            let m = cfg.model(id)?;
            if !m.enabled {
                bail!("{id} is turned off. Turn it on first.");
            }
            let gb = crate::hw::vram::estimate(m, None).total;
            total += gb;
            kept.push(json!({"id": id, "gb": (gb * 10.0).round() / 10.0}));
        }
    }
    if total > budget {
        bail!("Those need about {total:.1} GB together, but {budget:.1} GB is free to keep. Pick fewer or smaller models, or lower their context.");
    }
    {
        let mut c = engine.cfg.write().unwrap();
        for m in c.models.iter_mut() {
            m.resident = ids.contains(&m.id);
        }
    }
    engine.cfg.read().unwrap().persist(|raw| {
        if let Some(arr) = raw["models"].as_array_mut() {
            for m in arr.iter_mut() {
                let on = m["id"].as_str().map(|id| ids.iter().any(|x| x == id)).unwrap_or(false);
                if on {
                    m["resident"] = json!(true);
                } else if let Some(o) = m.as_object_mut() {
                    o.remove("resident");
                }
            }
        }
    });
    // Make room, then load the kept ones.
    for id in engine.scheduler.resident().keys().cloned().collect::<Vec<_>>() {
        if !ids.contains(&id) {
            let _ = engine.scheduler.unload(&id).await;
        }
    }
    let mut failed = vec![];
    for id in ids {
        match engine.scheduler.acquire(id, None).await {
            Ok(()) => engine.scheduler.release(id),
            Err(e) => failed.push(format!("{id}: {e}")),
        }
    }
    Ok(json!({"keep": kept, "gb": (total * 10.0).round() / 10.0, "budget": (budget * 10.0).round() / 10.0, "failed": failed}))
}

/// Load the kept models again (after an image, video or audio job used the GPU).
pub fn rewarm(engine: &Engine) {
    engine.scheduler.warm_residents(|id| engine.router.usable(id));
}

#[cfg(test)]
mod tests {
    #[test]
    fn coding_matters_most() {
        assert!(super::weight("code") > super::weight("write"));
    }
}
