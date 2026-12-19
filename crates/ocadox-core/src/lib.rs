//! Ocadox's engine.
//!
//! A small "brain" model splits a task into steps. Each step is routed to the
//! local model ("lobe") that's best at that kind of work, a VRAM-aware
//! scheduler swaps models in and out, and a governor keeps the hardware inside
//! the limits you set. The desktop app (Tauri) and the CLI both drive it
//! through [`Engine::call`].

pub mod agents;
pub mod askpass;
pub mod backends;
pub mod bench;
pub mod benchmark;
pub mod board;
pub mod book;
pub mod arch;
pub mod art;
pub mod audio;
pub mod checks;
pub mod folders;
pub mod browser;
pub mod budget;
pub mod cluster;
pub mod compare;
pub mod config;
pub mod connections;
pub mod copy;
pub mod context;
pub mod design;
pub mod diagnostics;
pub mod docs;
pub mod doctor;
pub mod doubt;
pub mod engine;
pub mod events;
pub mod failure;
pub mod github;
pub mod guard;
pub mod helpers;
pub mod history;
pub mod hooks;
pub mod hw;
pub mod keep;
pub mod launch;
pub mod leaderboard;
pub mod ledger;
pub mod lsp;
pub mod media;
pub mod localbench;
pub mod look;
pub mod mcp;
pub mod mcp_server;
pub mod oauth;
pub mod net;
pub mod nightshift;
pub mod orchestrator;
pub mod oldname;
pub mod pack;
pub mod patch;
pub mod proc;
pub mod projects;
pub mod pty;
pub mod threads;
pub mod vps;
pub mod repair;
pub mod run;
pub mod runstore;
pub mod report;
pub mod router;
pub mod sandbox;
pub mod schedules;
pub mod scheduler;
pub mod sfx;
pub mod search;
#[cfg(feature = "server")]
pub mod server;
pub mod setup;
pub mod skills;
pub mod specialist;
pub mod symbols;
pub mod terminal;
pub mod tools;
pub mod tournament;
pub mod tune;
pub mod workers;
pub mod web;
pub mod messages;

pub use config::Config;
pub use engine::Engine;
pub use events::Bus;

use std::time::Duration;

/// Wait until `cond` is true, checking every 25 ms. Ocadox's coordination is
/// simple polling on purpose: a handful of tasks, nothing latency-critical.
pub async fn wait_until(mut cond: impl FnMut() -> bool) {
    while !cond() {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
