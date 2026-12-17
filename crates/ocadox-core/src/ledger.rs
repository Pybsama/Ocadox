//! Ocadox's memory of what happened, on disk under .ocadox/:
//!
//!   transcripts/<run>/<step>.json  every step's full conversation, with its model and result
//!   outcomes.jsonl                 what became of each step: checks passed or failed, merged,
//!                                  discarded, undone, flagged by the vision check
//!   tasks.jsonl                    finished tasks with their start commit and checks, for replays
//!
//! This is what the night shift trains on and what `ocadox bench mine` replays.

use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

pub struct Ledger {
    dir: PathBuf,
}

impl Ledger {
    pub fn new(state_dir: &Path) -> Self {
        Self { dir: state_dir.to_path_buf() }
    }

    fn append(&self, file: &str, v: &Value) {
        let p = self.dir.join(file);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{v}");
        }
    }

    pub fn transcript(&self, run: &str, step: &str, v: &Value) {
        let d = self.dir.join("transcripts").join(run);
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(d.join(format!("{step}.json")), serde_json::to_string(v).unwrap_or_default());
    }

    /// Record what became of a step. `kind` is one of: check_pass, check_fail,
    /// merged, discarded, undone, look_issue, step_failed.
    pub fn outcome(&self, run: &str, step: &str, model: &str, skill: &str, kind: &str) {
        self.append("outcomes.jsonl", &json!({"run": run, "step": step, "model": model, "skill": skill, "outcome": kind, "at": crate::now_secs()}));
    }

    pub fn task(&self, v: &Value) {
        self.append("tasks.jsonl", v);
    }

    pub fn read_jsonl(&self, file: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join(file))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    pub fn read_transcript(&self, run: &str, step: &str) -> Option<Value> {
        serde_json::from_str(&std::fs::read_to_string(self.dir.join("transcripts").join(run).join(format!("{step}.json"))).ok()?).ok()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}
