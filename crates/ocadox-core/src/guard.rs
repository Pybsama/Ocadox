//! Keeps a run from pinning your GPU for hours.
//!
//! - **Repeats**: the same tool call several times in a row means the model
//!   is going in circles. First it's told so; if it keeps going, the step stops.
//! - **Stalls**: many turns with no file change and nothing new learned.
//!   Same treatment.
//! - **Budget**: a whole run past its time, token or energy limit stops, with
//!   a message saying which limit and how to raise it.

use crate::config::BudgetSpec;
use crate::run::Run;
use std::collections::HashSet;
use std::sync::atomic::Ordering;

#[derive(Debug)]
pub struct OverBudget(pub String);

impl std::fmt::Display for OverBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for OverBudget {}

/// Has the whole run gone past a limit?
pub fn over_budget(run: &Run, b: &BudgetSpec) -> Option<String> {
    let minutes = (crate::now_secs() - run.started) / 60.0;
    if let Some(m) = b.max_minutes {
        if minutes > m {
            return Some(format!("The run passed its time limit of {m} minutes, so it stopped. Raise budget.max_minutes in ocadox.config.json for bigger tasks."));
        }
    }
    let toks = run.tokens_in.load(Ordering::SeqCst) + run.tokens_out.load(Ordering::SeqCst);
    if let Some(t) = b.max_tokens {
        if toks > t {
            return Some(format!("The run passed its limit of {} tokens, so it stopped. Raise budget.max_tokens if it needs more.", t));
        }
    }
    if let Some(k) = b.max_kwh {
        let kwh = *run.energy_j.lock().unwrap() / 3.6e6;
        if kwh > k {
            return Some(format!("The run used more than {k} kWh, its energy limit, so it stopped. Raise budget.max_kwh if it needs more."));
        }
    }
    None
}

/// What the loop should do after a tool call.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    Fine,
    /// Tell the model this, and carry on.
    Nudge(String),
    /// Stop the step with this reason.
    Stop(String),
}

/// Per-step watcher.
pub struct Watch {
    repeat_limit: u32,
    stall_turns: u32,
    last: Option<String>,
    repeats: u32,
    stale: u32,
    seen: HashSet<u64>,
    nudged_repeat: bool,
    nudged_stall: bool,
}

impl Watch {
    pub fn new(b: &BudgetSpec) -> Self {
        Self { repeat_limit: b.repeat_limit.max(2), stall_turns: b.stall_turns.max(3), last: None, repeats: 0, stale: 0, seen: HashSet::new(), nudged_repeat: false, nudged_stall: false }
    }

    /// Record one call. `changed` is true when it wrote a file; `result` is what it got back.
    pub fn observe(&mut self, call: &str, changed: bool, result: &str) -> Verdict {
        if self.last.as_deref() == Some(call) {
            self.repeats += 1;
        } else {
            self.repeats = 1;
            self.last = Some(call.to_string());
        }
        let novel = self.seen.insert(crate::symbols::fnv(result.as_bytes()));
        if changed || novel {
            self.stale = 0;
        } else {
            self.stale += 1;
        }
        if self.repeats >= self.repeat_limit {
            if !self.nudged_repeat {
                self.nudged_repeat = true;
                return Verdict::Nudge(format!("You've made the same call {} times in a row and got the same result. Do something different: read another file, change your approach, or call finish and say what's blocking you.", self.repeats));
            }
            if self.repeats >= self.repeat_limit * 2 {
                return Verdict::Stop(format!("The model repeated the same call {} times and was stopped.", self.repeats));
            }
        }
        if self.stale >= self.stall_turns {
            if !self.nudged_stall {
                self.nudged_stall = true;
                self.stale = self.stall_turns / 2;
                return Verdict::Nudge(format!("Your last {} calls didn't change any file or find anything new. Make the change now, or call finish and say what's missing.", self.stall_turns));
            }
            return Verdict::Stop(format!("The model went {} turns without changing anything or learning something new, and was stopped.", self.stall_turns + self.stall_turns / 2));
        }
        Verdict::Fine
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_then_stop() {
        let mut w = Watch::new(&BudgetSpec { repeat_limit: 3, stall_turns: 100, ..Default::default() });
        assert_eq!(w.observe("a", false, "r1"), Verdict::Fine);
        assert_eq!(w.observe("a", false, "r1"), Verdict::Fine);
        assert!(matches!(w.observe("a", false, "r1"), Verdict::Nudge(_)));
        assert_eq!(w.observe("a", false, "r1"), Verdict::Fine);
        assert_eq!(w.observe("a", false, "r1"), Verdict::Fine);
        assert!(matches!(w.observe("a", false, "r1"), Verdict::Stop(_)));
    }

    #[test]
    fn stalls_reset_on_progress() {
        let mut w = Watch::new(&BudgetSpec { repeat_limit: 100, stall_turns: 4, ..Default::default() });
        w.observe("x", false, "same");
        for i in 0..3 {
            assert_eq!(w.observe(&format!("c{i}"), false, "same"), Verdict::Fine);
        }
        assert!(matches!(w.observe("c9", false, "same"), Verdict::Nudge(_)));
        assert_eq!(w.observe("w", true, "same"), Verdict::Fine, "a write is progress");
        for i in 0..3 {
            w.observe(&format!("d{i}"), false, "same");
        }
        assert!(matches!(w.observe("d9", false, "same"), Verdict::Stop(_)));
    }
}
