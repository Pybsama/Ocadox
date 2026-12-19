//! Everything belonging to one run of a task.

use crate::board::Board;
use crate::events::Bus;
use crate::sandbox::Sandbox;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
    /// Tokens sent to and received from models during this run.
    pub tokens_in: AtomicU64,
    pub tokens_out: AtomicU64,
    /// GPU energy attributed to this run, in joules, and whether power was ever measured.
    pub energy_j: Mutex<f64>,
    pub power_seen: AtomicBool,
    pub receipt: Mutex<Option<Value>>,
    /// Lines models wrote, with probabilities: {step, model, path, lines: [[text, p], ...]}.
    pub doubts: Mutex<Vec<Value>>,
    /// Benchmark replays don't record themselves as tasks or training data.
    pub is_replay: bool,
    /// Pins for this run only (benchmarks pin the model under test).
    pub pins: std::collections::BTreeMap<String, String>,
    /// Checker commands for this run only (replays use the task's own checks).
    pub checks: Option<Vec<String>>,
    /// The vision reviewer's latest 0–100 score per UI step.
    pub look_scores: Mutex<std::collections::BTreeMap<String, f64>>,
    /// Your pick in a visual tournament you're judging: (step id, attempt index).
    pub pick: Mutex<Option<(String, usize)>>,
    /// "build" (plan, edit, check) or "ask" (answer a question, change nothing).
    pub mode: String,
    /// "agent" or "steps" (see Config::default_style).
    pub style: String,
    /// A custom agent doing this run (see agents.rs).
    pub agent: Option<String>,
    /// A making command (/image, /music...) sets the kind of work, so the
    /// brain routes it straight to a fitting model: "fast", or "write".
    pub kind_hint: Option<String>,
    /// Best-of-N: how many attempts at the whole task (agent mode).
    pub attempts: u32,
    /// Folders this task may change (project-relative); empty: the whole
    /// project. Reading is never limited. See folders.rs.
    pub scope: Vec<String>,
    /// Quiet mode: works to the end without asking, shows only the result.
    pub quiet: bool,
    /// Changed files when the run started, so anything changed outside the
    /// scope during it can be undone at the end (your own changes stay).
    pub scope_start: Mutex<Option<crate::folders::Snapshot>>,
    /// Stop after planning so you can edit or approve the plan.
    pub review: bool,
    /// Your answer to the plan review: {"action": "approve"|"replan", ...}.
    pub plan_answer: Mutex<Option<Value>>,
    /// Where the task came from, when not typed: "follow-up", "issue #12", "schedule: nightly lint".
    pub source: Option<String>,
    /// Images attached to the task, written into the run's folder once it exists.
    pub attachments: Vec<(String, Vec<u8>)>,
    /// Ask mode's answer.
    pub answer: Mutex<Option<String>>,
    /// Let in by the run queue (counts toward parallel_runs).
    pub admitted: AtomicBool,
    /// Models that failed this run's current problem, so the next try goes
    /// to someone else (see escalate in the config).
    pub tried: Mutex<Vec<String>>,
    /// Turns the next model gets on its step before it's handed on (0: its full share).
    pub turn_cap: AtomicU32,
    /// The project's main language (rust, python...), for per-language records.
    pub lang: Mutex<Option<String>>,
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
    pub fn new(id: String, task: String, sandbox: Sandbox, bus: Bus, is_replay: bool) -> Self {
        Self {
            board: Mutex::new(Board::new(id.clone(), task.clone(), bus)),
            id,
            task,
            sandbox,
            state: Mutex::new("planning".into()),
            error: Mutex::new(None),
            stop: AtomicBool::new(false),
            attempt: AtomicU32::new(0),
            planner: Mutex::new(None),
            started: crate::now_secs(),
            tokens_in: AtomicU64::new(0),
            tokens_out: AtomicU64::new(0),
            energy_j: Mutex::new(0.0),
            power_seen: AtomicBool::new(false),
            receipt: Mutex::new(None),
            doubts: Mutex::new(vec![]),
            is_replay,
            pins: Default::default(),
            kind_hint: None,
            checks: None,
            look_scores: Mutex::new(Default::default()),
            pick: Mutex::new(None),
            mode: "build".into(),
            style: "steps".into(),
            agent: None,
            attempts: 1,
            scope: vec![],
            quiet: false,
            scope_start: Mutex::new(None),
            review: false,
            plan_answer: Mutex::new(None),
            source: None,
            attachments: vec![],
            admitted: AtomicBool::new(false),
            answer: Mutex::new(None),
            tried: Mutex::new(vec![]),
            turn_cap: AtomicU32::new(0),
            lang: Mutex::new(None),
        }
    }

    pub fn check_stopped(&self) -> anyhow::Result<()> {
        if self.stop.load(Ordering::SeqCst) {
            return Err(Stopped.into());
        }
        Ok(())
    }

    pub fn state(&self) -> String {
        self.state.lock().unwrap().clone()
    }

    pub fn active(&self) -> bool {
        matches!(self.state().as_str(), "planning" | "running" | "checking" | "review" | "queued")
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
            "quiet": self.quiet,
            "steps": b.steps,
            "notes": b.notes,
            "started": self.started,
            "receipt": *self.receipt.lock().unwrap(),
            "look_scores": *self.look_scores.lock().unwrap(),
            "mode": self.mode,
            "style": self.style,
            "agent": self.agent,
            "attempts": self.attempts,
            "review": self.review,
            "source": self.source,
            "messages": b.messages,
            "answer": *self.answer.lock().unwrap(),
            "root": self.sandbox.root(),
        })
    }
}
