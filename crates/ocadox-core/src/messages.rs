//! Message your workers from your phone, through a Telegram bot of your own.
//! Ocadox asks Telegram for new messages (no server or open port needed),
//! starts the jobs on your own models, and messages you back when a job is
//! done, with what changed and how to merge it.
//!
//! Only chats you've paired can use it: `ocadox message pair` (or the app)
//! shows a code, and you send `/pair <code>` to your bot. The text of your
//! messages goes through Telegram; your code and models stay on your PC.
//! Offline mode turns it off.
//!
//! What you can send:
//!   @ada add a pause menu          a job for a worker (also "ada: ...")
//!   /workers                       who's on the team
//!   /status                        what's running
//!   /merge <job> or /discard <job> take or drop a finished job's changes
//!   /teach ada <note>              add to a worker's memory
//!   /help

use crate::engine::Engine;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MessagesSpec {
    /// Your bot's token from @BotFather.
    pub telegram_token: String,
    /// Paired chats: only these can give jobs.
    pub chats: Vec<i64>,
    /// Telegram's API address (changed only for tests).
    pub telegram_api: String,
}

impl Default for MessagesSpec {
    fn default() -> Self {
        Self { telegram_token: String::new(), chats: vec![], telegram_api: "https://api.telegram.org".into() }
    }
}

static OFFSET: Mutex<i64> = Mutex::new(0);

pub fn status(engine: &Engine) -> Value {
    let c = engine.cfg.read().unwrap().messages.clone();
    json!({"telegram": !c.telegram_token.is_empty(), "paired": c.chats.len(), "offline": engine.offline.load(std::sync::atomic::Ordering::SeqCst)})
}

pub fn set_token(engine: &Engine, token: &str) -> Result<Value> {
    let token = token.trim().to_string();
    if !token.is_empty() && !token.contains(':') {
        bail!("That doesn't look like a bot token. @BotFather gives one like 123456:ABC-DEF...");
    }
    engine.cfg.write().unwrap().messages.telegram_token = token.clone();
    engine.cfg.read().unwrap().persist(|raw| raw["messages"]["telegram_token"] = json!(token));
    Ok(status(engine))
}

/// The pairing code on show is kept in a file, so `ocadox message pair` in a
/// terminal works with the app or `ocadox serve` that's answering messages.
fn pair_file(engine: &Engine) -> std::path::PathBuf {
    engine.cfg.read().unwrap().state_dir().join("pair-code.json")
}

/// A new pairing code, good for ten minutes.
pub fn pair_code(engine: &Engine) -> String {
    let code = format!("{:06}", rand::random::<u32>() % 1_000_000);
    let f = pair_file(engine);
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(&f, json!({"code": code, "until": crate::now_secs() + 600.0}).to_string());
    code
}

fn add_chat(engine: &Engine, chat: i64) {
    let chats = {
        let mut c = engine.cfg.write().unwrap();
        if !c.messages.chats.contains(&chat) {
            c.messages.chats.push(chat);
        }
        c.messages.chats.clone()
    };
    engine.cfg.read().unwrap().persist(|raw| raw["messages"]["chats"] = json!(chats));
}

const HELP: &str = "Send a job to a worker: @ada add a pause menu\n/workers: who's on the team\n/status: what's running\n/merge <job> or /discard <job>: take or drop a job's changes\n/teach ada <note>: add to a worker's memory";

/// What Ocadox answers a message from `chat`.
pub async fn handle(engine: &Arc<Engine>, chat: i64, text: &str) -> String {
    let text = text.trim();
    let paired = engine.cfg.read().unwrap().messages.chats.contains(&chat);
    if let Some(code) = text.strip_prefix("/pair") {
        let f = pair_file(engine);
        let saved: Value = std::fs::read_to_string(&f).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let ok = saved["code"].as_str() == Some(code.trim()) && crate::now_secs() < saved["until"].as_f64().unwrap_or(0.0);
        if ok {
            let _ = std::fs::remove_file(&f);
        }
        if ok {
            add_chat(engine, chat);
            return format!("Paired. You can message your workers here now.\n\n{HELP}");
        }
        return "That code is wrong or too old. Make a new one in Ocadox: ocadox message pair".into();
    }
    if !paired {
        return "This Ocadox isn't paired with you. On your PC, run `ocadox message pair` (or use the app's Messages section) and send /pair <code>.".into();
    }
    let (cmd, rest) = text.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((text, ""));
    match cmd {
        "/start" | "/help" => HELP.into(),
        "/workers" => {
            let w = crate::workers::list(engine);
            let list: Vec<String> = w.as_array().into_iter().flatten().map(|w| format!("@{}: {}", w["name"].as_str().unwrap_or(""), w["role"].as_str().unwrap_or(""))).collect();
            if list.is_empty() { "No workers yet. Hire one in Ocadox: ocadox worker new ada --template=engineer".into() } else { list.join("\n") }
        }
        "/status" => {
            let runs = engine.runs.lock().unwrap().clone();
            let active: Vec<String> = runs.iter().filter(|r| r.active()).map(|r| format!("{} ({}): {}", short(&r.id), r.state(), r.task.chars().take(60).collect::<String>())).collect();
            if active.is_empty() { "Nothing is running.".into() } else { active.join("\n") }
        }
        "/merge" | "/discard" => match find_run(engine, rest) {
            None => format!("There's no job {rest}. Send /status to see them."),
            Some(id) => match engine.call(&cmd[1..], vec![json!(id)]).await {
                Ok(v) if cmd == "/merge" => if v["ok"] == true { "Merged into your project.".into() } else { format!("Couldn't merge: {}", v["message"].as_str().unwrap_or("")) },
                Ok(_) => "Dropped those changes.".into(),
                Err(e) => e.to_string(),
            },
        },
        "/teach" => {
            let (name, note) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            match crate::workers::remember(engine, name.trim_start_matches('@'), note, "owner") {
                Ok(_) => format!("{} will remember that.", name.trim_start_matches('@')),
                Err(e) => e.to_string(),
            }
        }
        _ => {
            // "@ada do this" or "ada: do this"
            let (name, task) = if let Some(r) = text.strip_prefix('@') {
                r.split_once(char::is_whitespace).map(|(n, t)| (n.to_string(), t.trim().to_string())).unwrap_or((r.to_string(), String::new()))
            } else if let Some((n, t)) = text.split_once(':').filter(|(n, _)| !n.contains(' ') && crate::workers::is_worker(engine, n)) {
                (n.to_string(), t.trim().to_string())
            } else {
                return format!("Start with a worker's name, like @ada add a pause menu.\n\n{HELP}");
            };
            // Nobody is watching the PC: no questions, just the result.
            match crate::workers::ask(engine, &name, &task, true) {
                Ok(id) => format!("{name} is on it (job {}). I'll message you when it's done.", short(&id)),
                Err(e) => e.to_string(),
            }
        }
    }
}

fn short(id: &str) -> String {
    id.chars().take(6).collect()
}

fn find_run(engine: &Engine, id: &str) -> Option<String> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    engine.runs.lock().unwrap().iter().rev().find(|r| r.id.starts_with(id)).map(|r| r.id.clone())
}

fn api(engine: &Engine, method: &str) -> Result<String> {
    let c = engine.cfg.read().unwrap().messages.clone();
    if c.telegram_token.is_empty() {
        bail!("No Telegram bot is set up.");
    }
    let url = format!("{}/bot{}/{method}", c.telegram_api.trim_end_matches('/'), c.telegram_token);
    crate::net::check(engine.offline.load(std::sync::atomic::Ordering::SeqCst), &url, "messages")?;
    Ok(url)
}

pub async fn send(engine: &Engine, chat: i64, text: &str) -> Result<()> {
    let url = api(engine, "sendMessage")?;
    let text: String = text.chars().take(4000).collect();
    reqwest::Client::new().post(url).json(&json!({"chat_id": chat, "text": text})).timeout(Duration::from_secs(20)).send().await?.error_for_status()?;
    Ok(())
}

/// Ask Telegram once for new messages and answer them. `wait` is how long
/// Telegram may hold the request open when there's nothing new.
pub async fn poll_once(engine: &Arc<Engine>, wait: u64) -> Result<usize> {
    let url = api(engine, "getUpdates")?;
    let offset = *OFFSET.lock().unwrap();
    let r: Value = reqwest::Client::new().post(url).json(&json!({"offset": offset, "timeout": wait, "allowed_updates": ["message"]})).timeout(Duration::from_secs(wait + 15)).send().await?.json().await?;
    let mut n = 0;
    for u in r["result"].as_array().into_iter().flatten() {
        if let Some(id) = u["update_id"].as_i64() {
            *OFFSET.lock().unwrap() = id + 1;
        }
        let (Some(chat), Some(text)) = (u["message"]["chat"]["id"].as_i64(), u["message"]["text"].as_str()) else { continue };
        let reply = handle(engine, chat, text).await;
        send(engine, chat, &reply).await?;
        n += 1;
    }
    Ok(n)
}

/// What to tell you when a worker's job ends.
pub fn report(run: &crate::run::Run, state: &str, files: usize, added: u64, removed: u64) -> String {
    let who = run.agent.clone().unwrap_or_else(|| "Ocadox".into());
    let task: String = run.task.chars().take(120).collect();
    match state {
        "done" if files == 0 => format!("{who} finished \"{task}\" (job {}). Nothing in the project changed.", short(&run.id)),
        "done" => format!("{who} finished \"{task}\" (job {}): {files} file{} changed, +{added} −{removed}.\nSend /merge {} to take it or /discard {} to drop it.", short(&run.id), if files == 1 { "" } else { "s" }, short(&run.id), short(&run.id)),
        "review" => format!("{who} planned \"{task}\" (job {}) and is waiting for you to check the plan in Ocadox.", short(&run.id)),
        s => format!("{who} {} \"{task}\" (job {}). Look in Ocadox for why.", if s == "stopped" { "stopped on" } else { "couldn't finish" }, short(&run.id)),
    }
}

/// The background loops: answer messages, and report finished worker jobs.
pub fn start(engine: Arc<Engine>) {
    let me = engine.clone();
    tokio::spawn(async move {
        loop {
            let on = { !me.cfg.read().unwrap().messages.telegram_token.is_empty() } && !me.offline.load(std::sync::atomic::Ordering::SeqCst);
            if !on {
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
            if let Err(e) = poll_once(&me, 25).await {
                me.bus.log("warn", format!("Messages: {e}"));
                tokio::time::sleep(Duration::from_secs(20)).await;
            }
        }
    });
    let mut rx = engine.bus.subscribe();
    tokio::spawn(async move {
        while let Ok(e) = rx.recv().await {
            let state = e["state"].as_str().unwrap_or("");
            if e["type"] != "run" || !["done", "failed", "stopped", "review"].contains(&state) {
                continue;
            }
            let Some(run) = engine.runs.lock().unwrap().iter().find(|r| Some(r.id.as_str()) == e["runId"].as_str()).cloned() else { continue };
            let worker = run.agent.as_deref().is_some_and(|a| crate::workers::is_worker(&engine, a));
            let chats = engine.cfg.read().unwrap().messages.chats.clone();
            if !worker || chats.is_empty() || engine.cfg.read().unwrap().messages.telegram_token.is_empty() {
                continue;
            }
            let diff = run.sandbox.diff().await;
            let files = diff.lines().filter(|l| l.starts_with("diff --git")).count();
            let added = diff.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count() as u64;
            let removed = diff.lines().filter(|l| l.starts_with('-') && !l.starts_with("---")).count() as u64;
            let text = report(&run, state, files, added, removed);
            for c in chats {
                if let Err(err) = send(&engine, c, &text).await {
                    engine.bus.log("warn", format!("Messages: {err}"));
                }
            }
        }
    });
}
