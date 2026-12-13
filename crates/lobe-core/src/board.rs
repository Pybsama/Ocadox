//! The shared task board. Lobes don't talk to each other directly: each one
//! reads the board (task, plan, what earlier steps did, notes, last failure)
//! and writes back a summary and notes. That keeps every model's context short.

use crate::events::Bus;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Step {
    pub id: String,
    pub kind: String,
    pub goal: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default = "waiting")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    /// Sampling temperature for this step (best-of-N repeats use more variety).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
}

fn waiting() -> String {
    "waiting".into()
}

pub struct Board {
    pub run_id: String,
    pub task: String,
    /// In plan order.
    pub steps: Vec<Step>,
    pub notes: Vec<String>,
    /// The agent's to-do list (todowrite).
    pub todos: Vec<serde_json::Value>,
    /// Things you said to the run while it worked. Every later step sees them.
    pub messages: Vec<String>,
    pub last_failure: Option<String>,
    pub repo_map: String,
    bus: Bus,
}

impl Board {
    pub fn new(run_id: String, task: String, bus: Bus) -> Self {
        Self { run_id, task, steps: vec![], notes: vec![], todos: vec![], messages: vec![], last_failure: None, repo_map: String::new(), bus }
    }

    pub fn note(&mut self, text: &str) -> String {
        let t = text.trim();
        if !t.is_empty() {
            self.notes.push(t.to_string());
            self.bus.emit(json!({"type": "note", "runId": self.run_id, "text": t, "from": "agent"}));
        }
        "Noted.".into()
    }

    pub fn step(&self, id: &str) -> Option<&Step> {
        self.steps.iter().find(|s| s.id == id)
    }

    pub fn set_step(&mut self, step: Step) {
        self.bus.emit(json!({"type": "step", "runId": self.run_id, "step": step}));
        match self.steps.iter_mut().find(|s| s.id == step.id) {
            Some(s) => *s = step,
            None => self.steps.push(step),
        }
    }

    /// A compact view of the board for one step's prompt.
    pub fn brief(&self, for_step: &str) -> String {
        let mut out = format!("Task: {}\n\nPlan:\n", self.task);
        for s in &self.steps {
            let mark = match s.status.as_str() {
                "done" => "[x]",
                "failed" => "[!]",
                _ if s.id == for_step => "[>]",
                _ => "[ ]",
            };
            out.push_str(&format!("{mark} {} ({}): {}\n", s.id, s.kind, s.goal));
            if let Some(sum) = &s.summary {
                out.push_str(&format!("    result: {sum}\n"));
            }
        }
        if !self.notes.is_empty() {
            let start = self.notes.len().saturating_sub(12);
            out.push_str(&format!("\nNotes from earlier steps:\n- {}\n", self.notes[start..].join("\n- ")));
        }
        if !self.messages.is_empty() {
            out.push_str(&format!("\nMessages from the person you work for, sent during this run (they override the plan where they disagree):\n- {}\n", self.messages.join("\n- ")));
        }
        if let Some(f) = &self.last_failure {
            out.push_str(&format!("\nThe last check failed with:\n{f}\n"));
        }
        out
    }
}
