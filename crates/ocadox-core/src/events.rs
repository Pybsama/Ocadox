//! One event stream for everything. The desktop window, the browser UI and
//! the CLI all render from these events (plain JSON objects with a "type").

use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

#[derive(Clone)]
pub struct Bus {
    tx: broadcast::Sender<Value>,
    recent: Arc<Mutex<VecDeque<Value>>>,
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

impl Bus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(4096);
        Self { tx, recent: Arc::new(Mutex::new(VecDeque::new())) }
    }

    pub fn emit(&self, mut e: Value) {
        if let Some(o) = e.as_object_mut() {
            o.entry("at").or_insert(json!(crate::now_secs()));
        }
        let t = e["type"].as_str().unwrap_or("");
        if t != "token" && t != "hw" && t != "pty" {
            let mut r = self.recent.lock().unwrap();
            // Screenshots are big; late joiners get the review without the picture.
            let mut kept = e.clone();
            if let Some(o) = kept.as_object_mut() {
                o.remove("image");
            }
            r.push_back(kept);
            if r.len() > 600 {
                r.pop_front();
            }
        }
        let _ = self.tx.send(e);
    }

    pub fn log(&self, level: &str, text: impl Into<String>) {
        self.emit(json!({"type": "log", "level": level, "text": text.into()}));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.tx.subscribe()
    }

    /// Events for a client that connects after things started.
    pub fn history(&self) -> Vec<Value> {
        self.recent.lock().unwrap().iter().cloned().collect()
    }
}
