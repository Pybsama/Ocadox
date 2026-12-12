//! Keeps a conversation inside a model's context window.
//!
//! Token counts are estimated (about 3.5 characters per token for code), close
//! enough to decide when to compact. Past 70% of the window, the middle turns
//! are summarized by the fast lobe and replaced.

use serde_json::{json, Value};

pub const COMPACT_AT: f64 = 0.70;

pub fn tokens_str(s: &str) -> usize {
    (s.len() as f64 / 3.5).ceil() as usize
}

pub fn tokens(messages: &[Value]) -> usize {
    messages
        .iter()
        .map(|m| {
            4 + match &m["content"] {
                Value::String(s) => tokens_str(s),
                other => tokens_str(&other.to_string()),
            }
        })
        .sum()
}

pub fn needs_compaction(messages: &[Value], ctx: u64) -> bool {
    tokens(messages) as f64 > ctx as f64 * COMPACT_AT
}

/// Text of the middle turns to summarize, or None if there's nothing to compact.
/// Keeps the system prompt, the first user message and the last 4 turns.
pub fn middle_text(messages: &[Value]) -> Option<String> {
    if messages.len() <= 7 {
        return None;
    }
    let mut text = String::new();
    for m in &messages[2..messages.len() - 4] {
        let c = match &m["content"] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let c: String = c.chars().take(1500).collect();
        text.push_str(&format!("{}: {c}\n", m["role"].as_str().unwrap_or("").to_uppercase()));
    }
    Some(text)
}

pub fn replace_middle(messages: &[Value], summary: &str) -> Vec<Value> {
    let mut out = messages[..2].to_vec();
    out.push(json!({"role": "user", "content": format!("Summary of earlier turns in this step:\n{summary}")}));
    out.extend_from_slice(&messages[messages.len() - 4..]);
    out
}
