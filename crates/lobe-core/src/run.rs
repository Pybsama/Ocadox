//! Everything belonging to one run of a task.

use crate::board::Board;
use crate::sandbox::Sandbox;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

pub struct Run {
    pub id: String,
    pub task: String,
    pub sandbox: Sandbox,
    pub board: Mutex<Board>,
    pub state: Mutex<String>,
    pub error: Mutex<Option<String>>,
    pub stop: AtomicBool,
    pub attempt: AtomicU32,
    pub planner: Mutex<Option<String>>,
    pub started: f64,
}

#[derive(Debug)]
pub struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Stopped by you.")
    }
}
impl std::error::Error for Stopped {}

impl Run {
    pub fn check_stopped(&self) -> anyhow::Result<()> {
        if self.stop.load(Ordering::SeqCst) {
            return Err(Stopped.into());
        }
        Ok(())
    }

    pub fn state(&self) -> String {
        self.state.lock().unwrap().clone()
    }

    pub fn summary(&self) -> Value {
        let b = self.board.lock().unwrap();
        json!({
            "id": self.id,
            "task": self.task,
            "state": self.state(),
            "error": *self.error.lock().unwrap(),
            "branch": self.sandbox.branch(),
            "worktree": self.sandbox.is_worktree(),
            "steps": b.steps,
            "notes": b.notes,
            "started": self.started,
        })
    }
}
