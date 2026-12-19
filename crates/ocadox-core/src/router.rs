//! Picks which model (and adapter) handles a step.
//!
//!   1. Pins – "always use X for code" – beat everything.
//!   2. rules: a fixed skill → model table (falls through to scores if unset).
//!   3. scores: the highest skill score that fits the VRAM budget, minus a
//!      small penalty for having to swap a model in.
//!   4. learned (the default): the skill score blended with how often that
//!      model's work actually passed the checks for this kind of step. The
//!      config's scores are estimates on their own scale, so they're first
//!      calibrated: if the models you've used pass half as often as their
//!      scores suggest, every model's estimate is halved too. A model you've
//!      measured then competes fairly with ones you haven't.
//!
//! Every decision comes with a plain reason and the runners-up.

use crate::engine::{Availability, SharedCfg};
use crate::history::History;
use crate::hw::vram;
use crate::scheduler::Scheduler;
use anyhow::{bail, Result};
use serde::Serialize;
use std::sync::Arc;

/// How many results it takes before history outweighs the benchmark score.
const PRIOR_WEIGHT: f64 = 4.0;
/// Points subtracted per unit of expected load time.
const SWAP_PENALTY: f64 = 1.5;
/// Points off for a slow machine (a K80, say), per unit of speed it lacks,
/// while a full-speed one is free: at a quarter speed that's 30 points, so it
/// only gets work when the fast GPU is busy.
const SLOW_PENALTY: f64 = 40.0;
/// Points off for every model on a full-speed machine while all of those are
/// busy, so a free slower machine picks up the work instead of queueing.
/// (Without a slower machine this moves every candidate equally.)
const BUSY_PENALTY: f64 = 15.0;
/// Points subtracted from a model whose tool calls failed the model check
/// (`ocadox doctor`): agents work through tools, so any working model should win.
const BROKEN_TOOLS_PENALTY: f64 = 50.0;
/// Results a model needs in one language before its record there is used.
const LANG_MIN: u32 = 3;

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub model: String,
    pub score: f64,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Route {
    pub model: String,
    pub adapter: Option<String>,
    pub reason: String,
    pub candidates: Vec<Candidate>,
}

struct Cand {
    model: String,
    adapter: Option<String>,
    score: f64,
    note: String,
    /// Marked down by more than its score: its tool calls failed the model
    /// check, or it's on a slower machine while the fast GPU is free.
    held_back: bool,
}

pub struct Router {
    cfg: SharedCfg,
    scheduler: Arc<Scheduler>,
    history: Arc<History>,
    availability: Availability,
}

impl Router {
    pub fn new(cfg: SharedCfg, scheduler: Arc<Scheduler>, history: Arc<History>, availability: Availability) -> Self {
        Self { cfg, scheduler, history, availability }
    }

    /// Enabled, and not known to be offline or missing. Unchecked models count as usable.
    pub fn usable(&self, id: &str) -> bool {
        // "Only my other machines": nothing runs on this computer's GPU.
        {
            let c = self.cfg.read().unwrap();
            let here = self.scheduler.machine_of(id) == "local";
            if (here && !c.local_gpu) || (!here && !c.remote_gpus) {
                return false;
            }
        }
        let enabled = {
            let c = self.cfg.read().unwrap();
            c.model(id).map(|m| m.enabled).unwrap_or(false) && c.runnable(id)
        };
        enabled && self.availability.read().unwrap().get(id).map(|s| s == "ready").unwrap_or(true)
    }

    /// Route with extra pins that win over everything (a benchmark testing one model).
    pub fn route_with(&self, skill: &str, pins: &std::collections::BTreeMap<String, String>) -> Result<Route> {
        if let Some(m) = pins.get(skill) {
            if !self.usable(m) {
                bail!("{m} isn't available (not downloaded, backend offline, or turned off).");
            }
            return Ok(Route { model: m.clone(), adapter: None, reason: format!("Under test for {skill}"), candidates: vec![] });
        }
        self.route(skill)
    }

    pub fn route(&self, skill: &str) -> Result<Route> {
        self.route_lang(skill, None)
    }

    /// Route for work in one language (rust, python...): a model's record on
    /// that language counts once it has a few results there.
    pub fn route_lang(&self, skill: &str, lang: Option<&str>) -> Result<Route> {
        self.route_except(skill, lang, &[])
    }

    /// `route_lang` leaving out the models in `skip`, whose work failed
    /// earlier in the run, while another model of the same kind can do the
    /// step. When none can, it routes as if nobody had failed. Pins still win.
    pub fn route_except(&self, skill: &str, lang: Option<&str>, skip: &[String]) -> Result<Route> {
        let (pin, rule, mode) = {
            let c = self.cfg.read().unwrap();
            (c.pins.get(skill).cloned(), c.rules.get(skill).cloned(), c.routing.clone())
        };
        let mut skipped = String::new();
        if let Some(m) = pin {
            if self.usable(&m) {
                return Ok(Route { model: m, adapter: None, reason: format!("Pinned to {skill}"), candidates: vec![] });
            }
            skipped = format!("; pinned {m} isn't available");
        }
        if mode == "rules" {
            if let Some(m) = rule {
                if self.usable(&m) && !skip.contains(&m) {
                    return Ok(Route { model: m, adapter: None, reason: format!("Rule for {skill}"), candidates: vec![] });
                }
                if !skip.contains(&m) {
                    skipped = format!("; rule's {m} isn't available");
                }
            }
        }

        let mut cands = self.candidates(skill, &mode, lang);
        if !skip.is_empty() {
            let mut left_out: Vec<String> = cands.iter().filter(|c| skip.contains(&c.model)).map(|c| c.model.clone()).collect();
            left_out.dedup();
            cands.retain(|c| !skip.contains(&c.model));
            if cands.is_empty() {
                // Nobody else does this kind of work: someone who failed earlier is still the best bet.
                return self.route_except(skill, lang, &[]);
            }
            if !left_out.is_empty() {
                skipped.push_str(&format!("; left out {}, whose work failed earlier in this run", left_out.join(", ")));
            }
        }
        let mut label = skill.to_string();
        for fallback in ["reason", "code", "fast"] {
            if !cands.is_empty() {
                break;
            }
            // Nobody claims this skill (or nothing that does fits): use the next best kind.
            if fallback != skill {
                cands = self.candidates(fallback, &mode, lang);
                label = format!("{skill} (no {skill} model fits; using best {fallback})");
            }
        }
        if cands.is_empty() {
            bail!("No available model fits the VRAM budget. Check that your backends are running and the models are downloaded (ocadox models --check), or raise the budget.");
        }
        cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        // Switching models costs seconds on one GPU: a model that's loaded now
        // wins unless one that isn't is clearly better.
        let mut switch = None;
        let kept = |id: &str| self.scheduler.is_resident(id);
        if !kept(&cands[0].model) {
            if let Some(i) = cands.iter().position(|c| kept(&c.model) && c.score >= cands[0].score - crate::keep::SWITCH_MARGIN) {
                let k = cands.remove(i);
                switch = Some(format!("Already loaded for {label} ({:.0}); {} scores {:.0} but would mean switching models{skipped}", k.score, cands[0].model, cands[0].score));
                cands.insert(0, k);
            }
        }
        let top = &cands[0];
        let what = if mode == "learned" { "learned score" } else { "skill score" };
        Ok(Route {
            model: top.model.clone(),
            adapter: top.adapter.clone(),
            reason: switch.unwrap_or_else(|| format!("Best {what} for {label} ({:.0}){skipped}", top.score)),
            candidates: cands
                .iter()
                .take(4)
                .map(|c| Candidate {
                    model: match &c.adapter {
                        Some(a) => format!("{}+{a}", c.model),
                        None => c.model.clone(),
                    },
                    score: (c.score * 10.0).round() / 10.0,
                    note: c.note.clone(),
                })
                .collect(),
        })
    }

    /// Who takes a step over after the models in `tried` couldn't do it: none
    /// of those, and (with `bigger`) the biggest model that fits, since size
    /// is the best guess at reasoning when the first choice already failed.
    /// None when nobody else can, or the step is pinned to a model.
    pub fn escalate(&self, skill: &str, pins: &std::collections::BTreeMap<String, String>, lang: Option<&str>, tried: &[String], bigger: bool) -> Option<Route> {
        if pins.contains_key(skill) || self.cfg.read().unwrap().pins.get(skill).is_some_and(|m| self.usable(m)) {
            return None;
        }
        let mode = self.cfg.read().unwrap().routing.clone();
        let mut cands: Vec<Cand> = vec![];
        // A vision step needs a model that can see: only another vision model can take it.
        let kinds: &[&str] = if skill == "vision" { &["vision"] } else { &[skill, "code", "reason"] };
        for kind in kinds {
            cands = self.candidates(kind, &mode, lang).into_iter().filter(|c| !tried.contains(&c.model)).collect();
            if !cands.is_empty() {
                break;
            }
        }
        if cands.is_empty() {
            return None;
        }
        let size = |id: &str| self.cfg.read().unwrap().model(id).map(size_b).unwrap_or(0.0);
        let tried_max = tried.iter().map(|t| size(t)).fold(0.0, f64::max);
        cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        // The biggest one bigger than everything tried, among the models routing
        // would use now (not one whose tool calls failed the model check, nor
        // one on a slower machine while the fast GPU is free); else the best score.
        let biggest = if bigger {
            cands.iter().enumerate().filter(|(_, c)| !c.held_back && size(&c.model) > tried_max).max_by(|a, b| size(&a.1.model).partial_cmp(&size(&b.1.model)).unwrap_or(std::cmp::Ordering::Equal)).map(|(i, _)| i)
        } else {
            None
        };
        let top = cands.remove(biggest.unwrap_or(0));
        let why = if biggest.is_some() {
            format!("Handed on after {} couldn't finish it: the biggest model that fits ({:.0}B)", tried.join(", "), size(&top.model))
        } else {
            format!("Handed on after {} couldn't finish it: the next best for {skill} ({:.0})", tried.join(", "), top.score)
        };
        let mut rest: Vec<Candidate> = vec![Candidate { model: top.model.clone(), score: (top.score * 10.0).round() / 10.0, note: top.note.clone() }];
        rest.extend(cands.iter().take(3).map(|c| Candidate { model: c.model.clone(), score: (c.score * 10.0).round() / 10.0, note: c.note.clone() }));
        Some(Route { model: top.model, adapter: top.adapter, reason: why, candidates: rest })
    }

    /// Usable (model, adapter) pairs for a skill, best first. Used by tournaments.
    pub fn ranked(&self, skill: &str) -> Vec<(String, Option<String>)> {
        let mode = self.cfg.read().unwrap().routing.clone();
        let mut c = self.candidates(skill, &mode, None);
        c.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        let mut seen = std::collections::HashSet::new();
        c.into_iter().filter(|x| seen.insert(x.model.clone())).map(|x| (x.model, x.adapter)).collect()
    }

    /// How the config's scores for `skill` compare with real results: passes
    /// seen divided by passes the scores predicted, over every model with a
    /// record. 1 with no record yet.
    fn calibration(&self, skill: &str, models: &[crate::config::ModelSpec]) -> f64 {
        let (mut seen, mut expected) = (0.0, 0.0);
        for m in models {
            let base = m.skills.get(skill).copied().unwrap_or(0.0);
            let (p, f) = self.history.get(&m.id, skill);
            if base > 0.0 && p + f > 0 {
                seen += p as f64;
                expected += base / 100.0 * (p + f) as f64;
            }
        }
        if expected < 1.0 {
            return 1.0;
        }
        (seen / expected).clamp(0.1, 1.5)
    }

    /// A score as routing sees it, before load-time penalties, and where it came from.
    fn blend(&self, model_id: &str, skill: &str, base: f64, k: f64, mode: &str) -> (f64, String) {
        self.blend_lang(model_id, skill, None, base, k, mode)
    }

    /// `blend`, using the model's record in one language when it has enough of one.
    fn blend_lang(&self, model_id: &str, skill: &str, lang: Option<&str>, base: f64, k: f64, mode: &str) -> (f64, String) {
        if mode != "learned" {
            return (base, "estimate".into());
        }
        let prior = (base / 100.0 * k).min(0.99);
        if let Some(l) = lang {
            let (p, f) = self.history.get(model_id, &format!("{skill}:{l}"));
            if p + f >= LANG_MIN {
                let n = (p + f) as f64;
                return ((prior * PRIOR_WEIGHT + p as f64) / (PRIOR_WEIGHT + n) * 100.0, format!("{p}/{} passed in {l}", p + f));
            }
        }
        let (p, f) = self.history.get(model_id, skill);
        if p + f == 0 {
            return (prior * 100.0, "estimate".into());
        }
        let n = (p + f) as f64;
        ((prior * PRIOR_WEIGHT + p as f64) / (PRIOR_WEIGHT + n) * 100.0, format!("{p}/{} passed", p + f))
    }

    /// Each of a model's skills with the score routing uses for it, and whether
    /// that comes from real results. For showing in the app.
    pub fn scores_for(&self, m: &crate::config::ModelSpec, models: &[crate::config::ModelSpec], mode: &str) -> serde_json::Value {
        let mut o = serde_json::Map::new();
        for (skill, &base) in &m.skills {
            if base <= 0.0 {
                continue;
            }
            let k = if mode == "learned" { self.calibration(skill, models) } else { 1.0 };
            let (score, _) = self.blend(&m.id, skill, base, k, mode);
            let (p, f) = self.history.get(&m.id, skill);
            o.insert(skill.clone(), serde_json::json!({"score": (score * 10.0).round() / 10.0, "results": if mode == "learned" { p + f } else { 0 }}));
        }
        serde_json::Value::Object(o)
    }

    /// Models whose tool calls the last model check found unusable.
    fn broken_tools(&self) -> std::collections::HashSet<String> {
        let p = self.cfg.read().unwrap().state_dir().join("doctor.json");
        let v: serde_json::Value = std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        v["models"].as_array().into_iter().flatten().filter(|r| r["tool_calls"] == "broken" && r["native_tools"] != "works").filter_map(|r| r["model"].as_str().map(String::from)).collect()
    }

    fn candidates(&self, skill: &str, mode: &str, lang: Option<&str>) -> Vec<Cand> {
        let models = self.cfg.read().unwrap().models.clone();
        let broken = self.broken_tools();
        let k = if mode == "learned" { self.calibration(skill, &models) } else { 1.0 };
        let mut out = vec![];
        let fast_free = self.scheduler.fast_machine_free();
        // With only other machines in use, "slower than this computer" means nothing.
        let compare_speed = self.cfg.read().unwrap().local_gpu;
        for m in &models {
            if vram::estimate(m, None).total > self.scheduler.budget_for(&m.id) || !self.usable(&m.id) {
                continue;
            }
            if skill == "vision" && !m.vision {
                continue;
            }
            let mut options = vec![(None, m.skills.get(skill).copied().unwrap_or(0.0))];
            for a in &m.adapters {
                options.push((Some(a.name.clone()), a.skills.get(skill).copied().unwrap_or(0.0)));
            }
            for (adapter, base) in options {
                if base <= 0.0 {
                    continue;
                }
                let (mut score, mut note) = self.blend_lang(&m.id, skill, lang, base, k, mode);
                let mut held_back = false;
                if broken.contains(&m.id) {
                    score -= BROKEN_TOOLS_PENALTY;
                    note.push_str(", tool calls failed the model check");
                    held_back = true;
                }
                let speed = self.scheduler.speed_of(&m.id);
                if compare_speed && speed < 0.99 {
                    if fast_free {
                        score -= (1.0 - speed) * SLOW_PENALTY;
                        held_back = true;
                        note.push_str(", slower machine (used when the fast GPU is busy)");
                    } else {
                        note.push_str(", on the slower machine while the fast GPU is busy");
                    }
                } else if compare_speed && !fast_free {
                    score -= BUSY_PENALTY;
                    note.push_str(", its GPU is busy");
                }
                let swap = self.scheduler.swap_cost(&m.id);
                score -= swap * SWAP_PENALTY;
                if swap > 0.0 {
                    note.push_str(", needs loading");
                }
                out.push(Cand { model: m.id.clone(), adapter, score, note, held_back });
            }
        }
        out
    }
}

/// A model's size in billions of parameters: from the config, else from its
/// name ("qwen3-coder-30b-a3b" is 30), else from its file size.
pub fn size_b(m: &crate::config::ModelSpec) -> f64 {
    if let Some(p) = m.params_b {
        return p;
    }
    let re = regex::Regex::new(r"(?i)(?:^|[^a-z0-9.])(\d+(?:\.\d+)?)\s*b(?:[^a-z]|$)").expect("valid regex");
    let named = [m.id.as_str(), m.model.as_str()].iter().flat_map(|t| re.captures_iter(t).filter_map(|c| c[1].parse::<f64>().ok()).collect::<Vec<_>>()).fold(0.0, f64::max);
    if named > 0.0 {
        return named;
    }
    m.file_gb.map(|g| g / 0.6).unwrap_or(0.0)
}

#[cfg(test)]
mod size_tests {
    #[test]
    fn reads_sizes_from_names() {
        let m = |id: &str| serde_json::from_value::<crate::config::ModelSpec>(serde_json::json!({"id": id, "backend": "b", "model": id})).unwrap();
        assert_eq!(super::size_b(&m("qwen3-coder-30b-a3b")), 30.0);
        assert_eq!(super::size_b(&m("qwen3.5-9b")), 9.0);
        assert_eq!(super::size_b(&m("gpt-oss:20b")), 20.0);
        assert_eq!(super::size_b(&m("llama3.2:3b-instruct")), 3.0);
        assert_eq!(super::size_b(&m("mystery")), 0.0);
    }
}
