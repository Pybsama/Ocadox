//! Real terminals inside Ocadox, like an ADE's: each tab is a pseudo-terminal
//! (ConPTY on Windows) running your shell or `ocadox chat`, in your project or
//! in a task's own copy of it. The app draws them with xterm.js.
//!
//! Output goes out as "pty" events, gathered into chunks so a busy build
//! doesn't flood the app; input, resizing and closing come back through the
//! API. These are your own terminals: no approvals, no sandbox, and not over
//! phone access (the server refuses them from other machines).

use crate::engine::Engine;
use anyhow::{anyhow, bail, Result};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

struct Session {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    title: String,
    run: Option<String>,
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static S: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

fn default_shell() -> (String, Vec<String>) {
    if cfg!(windows) {
        // PowerShell 7 if it's there, else Windows PowerShell.
        let ps = crate::proc::which("pwsh").or_else(|| crate::proc::which("powershell")).unwrap_or_else(|| "cmd.exe".into());
        (ps, vec!["-NoLogo".into()])
    } else {
        (std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into()), vec!["-l".into()])
    }
}

/// Open a terminal. `what`: "shell" (default) or "chat" (the terminal app).
/// `run_id`: a task whose copy of the project it works in. Returns its id.
pub fn open(engine: &Arc<Engine>, what: &str, run_id: Option<&str>, cols: u16, rows: u16) -> Result<Value> {
    let run = run_id.filter(|r| !r.is_empty()).map(|r| engine.runs.lock().unwrap().iter().rev().find(|x| x.id.starts_with(r)).cloned().ok_or_else(|| anyhow!("There's no task {r}."))).transpose()?;
    let cwd = match &run {
        Some(r) => r.sandbox.root(),
        None => engine.cfg.read().unwrap().workspace.clone(),
    };
    let (prog, args, title) = match what {
        "chat" => {
            let ocadox = crate::launch::find_ocadox().ok_or_else(crate::launch::missing)?;
            // Same models and settings as this window, working in the chosen folder.
            let mut a = vec!["chat".to_string()];
            if engine.demo {
                a.push("--demo".into());
            } else if let Some(p) = engine.cfg.read().unwrap().path.clone() {
                a.push(format!("--config={}", p.display()));
            }
            a.push(format!("--workspace={cwd}"));
            (ocadox.to_string_lossy().to_string(), a, "ocadox chat".to_string())
        }
        "" | "shell" => {
            let (p, a) = default_shell();
            let name = std::path::Path::new(&p).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "shell".into());
            (p, a, name)
        }
        other => bail!("There's no terminal kind {other}: use shell or chat."),
    };
    let pair = native_pty_system().openpty(PtySize { rows: rows.max(5), cols: cols.max(20), pixel_width: 0, pixel_height: 0 }).map_err(|e| anyhow!("Couldn't open a terminal: {e}"))?;
    let mut cmd = CommandBuilder::new(&prog);
    cmd.args(&args);
    cmd.cwd(&cwd);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("OCADOX_TERMINAL", "1");
    let child = pair.slave.spawn_command(cmd).map_err(|e| anyhow!("Couldn't start {prog}: {e}"))?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().map_err(|e| anyhow!("{e}"))?;
    let writer = pair.master.take_writer().map_err(|e| anyhow!("{e}"))?;
    let id = format!("t{:06x}", rand::random::<u32>() & 0xff_ffff);
    let title = match &run {
        Some(r) => format!("{title} · {}", r.task.lines().next().unwrap_or("").chars().take(30).collect::<String>()),
        None => title,
    };
    sessions().lock().unwrap().insert(id.clone(), Session { master: pair.master, writer, child, title: title.clone(), run: run.as_ref().map(|r| r.id.clone()) });

    // Read on a thread (the PTY blocks) and send out in chunks.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let bus = engine.bus.clone();
    let tid = id.clone();
    tokio::spawn(async move {
        let mut carry: Vec<u8> = vec![];
        loop {
            let Some(first) = rx.recv().await else { break };
            carry.extend(first);
            // Gather what else comes in the next moment into one event.
            tokio::time::sleep(Duration::from_millis(12)).await;
            while let Ok(more) = rx.try_recv() {
                carry.extend(more);
                if carry.len() > 256 * 1024 {
                    break;
                }
            }
            // Send whole characters only; keep a split one for next time.
            let cut = match std::str::from_utf8(&carry) {
                Ok(_) => carry.len(),
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                Err(_) => carry.len(),
            };
            let text = String::from_utf8_lossy(&carry[..cut]).into_owned();
            carry.drain(..cut);
            if !text.is_empty() {
                bus.emit(json!({"type": "pty", "id": tid, "data": text}));
            }
        }
        let code = sessions().lock().unwrap().remove(&tid).and_then(|mut s| s.child.wait().ok()).map(|st| st.exit_code());
        bus.emit(json!({"type": "pty", "id": tid, "exit": code}));
    });
    Ok(json!({"id": id, "title": title, "cwd": cwd, "run": run.map(|r| r.id.clone())}))
}

pub fn input(id: &str, data: &str) -> Result<()> {
    let mut all = sessions().lock().unwrap();
    let s = all.get_mut(id).ok_or_else(|| anyhow!("That terminal has closed."))?;
    s.writer.write_all(data.as_bytes())?;
    s.writer.flush()?;
    Ok(())
}

pub fn resize(id: &str, cols: u16, rows: u16) -> Result<()> {
    let all = sessions().lock().unwrap();
    let s = all.get(id).ok_or_else(|| anyhow!("That terminal has closed."))?;
    s.master.resize(PtySize { rows: rows.max(2), cols: cols.max(10), pixel_width: 0, pixel_height: 0 }).map_err(|e| anyhow!("{e}"))
}

pub fn close(id: &str) -> Result<()> {
    if let Some(mut s) = sessions().lock().unwrap().remove(id) {
        let _ = s.child.kill();
    }
    Ok(())
}

pub fn list() -> Value {
    let all = sessions().lock().unwrap();
    json!(all.iter().map(|(id, s)| json!({"id": id, "title": s.title, "run": s.run})).collect::<Vec<_>>())
}

