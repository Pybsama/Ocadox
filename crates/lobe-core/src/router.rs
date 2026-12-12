//! Picks which model (and adapter) handles a step.
//!
//!   1. Pins – "always use X for code" – beat everything.
//!   2. rules: a fixed skill → model table (falls through to scores if unset).
//!   3. scores: the highest skill score that fits the VRAM budget, minus a
//!      small penalty for having to swap a model in.
//!   4. learned: the skill score blended with how often that model's work
//!      actually passed the checker for this kind of step.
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
        let enabled = self.cfg.read().unwrap().model(id).map(|m| m.enabled).unwrap_or(false);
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
                if self.usable(&m) {
                    return Ok(Route { model: m, adapter: None, reason: format!("Rule for {skill}"), candidates: vec![] });
                }
                skipped = format!("; rule's {m} isn't available");
            }
        }

        let mut cands = self.candidates(skill, &mode);
        let mut label = skill.to_string();
        for fallback in ["reason", "code", "fast"] {
            if !cands.is_empty() {
                break;
            }
            // Nobody claims this skill (or nothing that does fits): use the next best kind.
            if fallback != skill {
                cands = self.candidates(fallback, &mode);
                label = format!("{skill} (no {skill} model fits; using best {fallback})");
            }
        }
        if cands.is_empty() {
            bail!("No available model fits the VRAM budget. Check that your backends are running and the models are downloaded (lobe models --check), or raise the budget.");
        }
        cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        let top = &cands[0];
        let what = if mode == "learned" { "learned score" } else { "skill score" };
        Ok(Route {
            model: top.model.clone(),
            adapter: top.adapter.clone(),
            reason: format!("Best {what} for {label} ({:.0}){skipped}", top.score),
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

    /// Usable (model, adapter) pairs for a skill, best first. Used by tournaments.
    pub fn ranked(&self, skill: &str) -> Vec<(String, Option<String>)> {
        let mode = self.cfg.read().unwrap().routing.clone();
        let mut c = self.candidates(skill, &mode);
        c.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        let mut seen = std::collections::HashSet::new();
        c.into_iter().filter(|x| seen.insert(x.model.clone())).map(|x| (x.model, x.adapter)).collect()
    }

    fn candidates(&self, skill: &str, mode: &str) -> Vec<Cand> {
        let budget = self.scheduler.budget();
        let models = self.cfg.read().unwrap().models.clone();
        let mut out = vec![];
        for m in &models {
            if vram::estimate(m, None).total > budget || !self.usable(&m.id) {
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
                let mut score = base;
                let mut note = "benchmark".to_string();
                if mode == "learned" {
                    let (p, f) = self.history.get(&m.id, skill);
                    let n = (p + f) as f64;
                    if n > 0.0 {
                        score = ((base / 100.0) * PRIOR_WEIGHT + p as f64) / (PRIOR_WEIGHT + n) * 100.0;
                        note = format!("{p}/{} passed", p + f);
                    }
                }
                let swap = self.scheduler.swap_cost(&m.id);
                score -= swap * SWAP_PENALTY;
                if swap > 0.0 {
                    note.push_str(", needs loading");
                }
                out.push(Cand { model: m.id.clone(), adapter, score, note });
            }
        }
        out
    }
}
