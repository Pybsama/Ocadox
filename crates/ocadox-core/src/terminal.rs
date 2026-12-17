//! The terminal pane: your own commands, in your project or in a run's copy
//! of it. Output streams to the app as "term" events (colours kept); the pane
//! turns ANSI colour codes into styled text. These are your commands, so they
//! skip agent approval and the sandbox. They aren't offered over phone access.

use crate::engine::Engine;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::ChildStdin;

struct Running {
    stdin: Option<ChildStdin>,
    kill: Option<tokio::sync::oneshot::Sender<()>>,
}

fn running() -> &'static Mutex<HashMap<String, Arc<tokio::sync::Mutex<Running>>>> {
    static R: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<Running>>>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Start `command` in the project, or in run `run_id`'s folder. Returns its id.
pub async fn start(engine: &Arc<Engine>, command: &str, run_id: Option<&str>) -> Result<Value> {
    let command = command.trim();
    if command.is_empty() {
        bail!("Type a command first.");
    }
    let cwd = match run_id.filter(|r| !r.is_empty()) {
        Some(r) => engine.runs.lock().unwrap().iter().find(|x| x.id == r).map(|x| x.sandbox.root()).ok_or_else(|| anyhow!("No run {r}."))?,
        None => engine.cfg.read().unwrap().workspace.clone(),
    };
    let argv = crate::proc::shell(command);
    let mut cmd = tokio::process::Command::new(&argv[0]);
    crate::proc::no_window(&mut cmd);
    cmd.args(&argv[1..])
        .current_dir(&cwd)
        .env("FORCE_COLOR", "1")
        .env("CLICOLOR_FORCE", "1")
        .env("CARGO_TERM_COLOR", "always")
        .env("TERM", "xterm-256color")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000); // no console window
    }
    let mut child = cmd.spawn().map_err(|e| anyhow!("Couldn't start it: {e}"))?;
    let id = format!("t{:06x}", rand::random::<u32>() & 0xffffff);
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let entry = Arc::new(tokio::sync::Mutex::new(Running { stdin: child.stdin.take(), kill: Some(tx) }));
    running().lock().unwrap().insert(id.clone(), entry);
    let bus = engine.bus.clone();
    bus.emit(json!({"type": "term", "id": id, "start": command, "cwd": cwd}));

    let pump = |mut r: Box<dyn tokio::io::AsyncRead + Unpin + Send>, bus: crate::events::Bus, id: String, stream: &'static str| async move {
        let mut buf = vec![0u8; 8192];
        let mut carry: Vec<u8> = vec![];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    carry.extend_from_slice(&buf[..n]);
                    // Don't split a UTF-8 character across two events.
                    let cut = match std::str::from_utf8(&carry) {
                        Ok(_) => carry.len(),
                        Err(e) if e.error_len().is_none() => e.valid_up_to(),
                        Err(_) => carry.len(),
                    };
                    let text = String::from_utf8_lossy(&carry[..cut]).to_string();
                    carry.drain(..cut);
                    bus.emit(json!({"type": "term", "id": id, "data": text, "stream": stream}));
                }
            }
        }
    };
    let out = tokio::spawn(pump(Box::new(child.stdout.take().unwrap()), bus.clone(), id.clone(), "out"));
    let err = tokio::spawn(pump(Box::new(child.stderr.take().unwrap()), bus.clone(), id.clone(), "err"));
    let id2 = id.clone();
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        let status = tokio::select! {
            s = child.wait() => s.ok().and_then(|s| s.code()),
            _ = rx => { let _ = child.kill().await; None }
        };
        let _ = out.await;
        let _ = err.await;
        running().lock().unwrap().remove(&id2);
        bus.emit(json!({"type": "term", "id": id2, "exit": status, "seconds": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0}));
    });
    Ok(json!({"id": id, "cwd": cwd}))
}

/// Type into a running command (a line, with the newline added).
pub async fn input(id: &str, text: &str) -> Result<()> {
    let e = running().lock().unwrap().get(id).cloned().ok_or_else(|| anyhow!("That command has finished."))?;
    let mut r = e.lock().await;
    let stdin = r.stdin.as_mut().ok_or_else(|| anyhow!("That command doesn't take input."))?;
    stdin.write_all(format!("{text}\n").as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

/// Stop a running command (Ctrl+C in the pane).
pub async fn stop(id: &str) -> Result<()> {
    let e = running().lock().unwrap().get(id).cloned().ok_or_else(|| anyhow!("That command has finished."))?;
    if let Some(k) = e.lock().await.kill.take() {
        let _ = k.send(());
    }
    Ok(())
}
