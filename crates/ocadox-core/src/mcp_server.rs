//! Ocadox as an MCP server: other apps (VS Code, Claude Desktop, Cursor,
//! another agent) can hand tasks to Ocadox's brain and your local models.
//! `ocadox mcp` speaks MCP over stdio. If Ocadox is already running for the
//! project (the app or `ocadox serve`), it passes everything to it, so there's
//! one Ocadox and one GPU schedule; otherwise it runs Ocadox itself.
//!
//! Tools: ocadox_task (do something, slash commands like /image included),
//! ocadox_ask (a question about the project), ocadox_status, ocadox_diff,
//! ocadox_merge, ocadox_discard and ocadox_worker.

use crate::engine::Engine;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// Where calls go: the Ocadox that's already running, or one of our own.
pub enum Backend {
    Http { url: String, token: String, client: reqwest::Client },
    Local(Arc<Engine>),
}

impl Backend {
    /// The running Ocadox for this project, if its serve.json answers.
    pub async fn running(state_dir: &std::path::Path) -> Option<Backend> {
        let info: Value = serde_json::from_str(&std::fs::read_to_string(state_dir.join("serve.json")).ok()?).ok()?;
        let b = Backend::Http { url: info["url"].as_str()?.trim_end_matches('/').to_string(), token: info["token"].as_str()?.to_string(), client: reqwest::Client::builder().timeout(Duration::from_secs(60)).build().ok()? };
        b.call("state", vec![]).await.ok().map(|_| b)
    }

    pub async fn call(&self, method: &str, args: Vec<Value>) -> Result<Value> {
        match self {
            Backend::Local(e) => e.call(method, args).await,
            Backend::Http { url, token, client } => {
                let r: Value = client.post(format!("{url}/api/{method}")).header("x-ocadox-token", token).json(&args).send().await.map_err(|e| anyhow!("Ocadox isn't answering: {e}"))?.json().await?;
                if r["ok"] == true {
                    Ok(r["result"].clone())
                } else {
                    bail!("{}", r["error"].as_str().unwrap_or("Ocadox couldn't do that."))
                }
            }
        }
    }
}

pub fn tools() -> Value {
    json!([
        {"name": "ocadox_task", "description": "Have Ocadox do something in the project with the user's local models: build a feature, fix a bug, write docs, or make things with slash commands (/image, /video, /paint, /promo, /voice, /music, /sound, /book). Ocadox plans it, routes each part to the best local model, runs the project's tests, and works in its own copy: nothing changes in the project until ocadox_merge. Waits up to wait_seconds, then reports; check later with ocadox_status.",
         "inputSchema": {"type": "object", "properties": {"task": {"type": "string"}, "wait_seconds": {"type": "integer", "description": "How long to wait for it to finish (default 600)"}}, "required": ["task"]}},
        {"name": "ocadox_ask", "description": "Ask Ocadox a question about the project (how something works, where something is). Answered by the user's local models; changes nothing.",
         "inputSchema": {"type": "object", "properties": {"question": {"type": "string"}}, "required": ["question"]}},
        {"name": "ocadox_status", "description": "Where an Ocadox task is (give its id), or the latest tasks.", "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}}},
        {"name": "ocadox_diff", "description": "The changes a finished Ocadox task made, as a diff.", "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}},
        {"name": "ocadox_merge", "description": "Take a finished Ocadox task's changes into the project.", "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}},
        {"name": "ocadox_discard", "description": "Drop an Ocadox task's changes.", "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}},
        {"name": "ocadox_worker", "description": "Give one of the user's Ocadox workers (AI coworkers with their own memory) a job. Without a name, lists the workers.", "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}, "task": {"type": "string"}}}}
    ])
}

async fn wait(b: &Backend, id: &str, secs: u64) -> Result<Value> {
    let until = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let info = b.call("runInfo", vec![json!(id)]).await?;
        if info["active"] != true || std::time::Instant::now() > until {
            return Ok(info);
        }
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
}

fn report(info: &Value) -> String {
    let id = info["id"].as_str().unwrap_or("");
    let state = info["state"].as_str().unwrap_or("");
    if info["active"] == true {
        return format!("Task {id} is still going ({state}). Check it with ocadox_status.");
    }
    if info["mode"] == "ask" {
        return info["answer"].as_str().map(String::from).unwrap_or_else(|| format!("Ocadox couldn't answer: {}", info["error"].as_str().unwrap_or(state)));
    }
    match state {
        "done" if info["files"].as_u64().unwrap_or(0) == 0 => format!("Task {id} is done. Nothing in the project changed."),
        "done" => format!("Task {id} is done: {} file(s) changed, +{} -{}. Nothing is in the project yet: look with ocadox_diff, then ocadox_merge or ocadox_discard.", info["files"], info["added"], info["removed"]),
        "merged" => format!("Task {id} is merged into the project."),
        "discarded" => format!("Task {id} was dropped."),
        s => format!("Task {id} didn't finish ({s}): {}", info["error"].as_str().unwrap_or("see Ocadox for why")),
    }
}

/// Run one tool call.
pub async fn call(b: &Backend, tool: &str, a: &Value) -> Result<String> {
    let s = |k: &str| a[k].as_str().unwrap_or("").trim().to_string();
    match tool {
        "ocadox_task" => {
            let r = b.call("startRun", vec![json!(s("task")), json!({"quiet": true, "source": "mcp"})]).await?;
            let id = r["runId"].as_str().unwrap_or("").to_string();
            Ok(report(&wait(b, &id, a["wait_seconds"].as_u64().unwrap_or(600)).await?))
        }
        "ocadox_ask" => {
            let r = b.call("startRun", vec![json!(s("question")), json!({"mode": "ask", "quiet": true, "source": "mcp"})]).await?;
            let id = r["runId"].as_str().unwrap_or("").to_string();
            Ok(report(&wait(b, &id, 600).await?))
        }
        "ocadox_status" => {
            if s("id").is_empty() {
                let list = b.call("runInfo", vec![]).await?;
                let lines: Vec<String> = list.as_array().into_iter().flatten().map(|r| format!("{} {} {}", r["id"].as_str().unwrap_or(""), r["state"].as_str().unwrap_or(""), r["task"].as_str().unwrap_or(""))).collect();
                Ok(if lines.is_empty() { "No tasks yet.".into() } else { lines.join("\n") })
            } else {
                Ok(report(&b.call("runInfo", vec![json!(s("id"))]).await?))
            }
        }
        "ocadox_diff" => {
            let d = b.call("diff", vec![json!(s("id"))]).await?;
            let text = d.as_str().map(String::from).or_else(|| d["diff"].as_str().map(String::from)).unwrap_or_else(|| d.to_string());
            Ok(text.chars().take(40_000).collect())
        }
        "ocadox_merge" => {
            let r = b.call("merge", vec![json!(s("id"))]).await?;
            Ok(if r["ok"] == false { format!("Couldn't merge: {}", r["message"].as_str().unwrap_or("")) } else { "Merged into the project.".into() })
        }
        "ocadox_discard" => {
            b.call("discard", vec![json!(s("id"))]).await?;
            Ok("Dropped.".into())
        }
        "ocadox_worker" => {
            if s("name").is_empty() {
                let w = b.call("workers", vec![]).await?;
                let lines: Vec<String> = w["workers"].as_array().into_iter().flatten().map(|w| format!("{}: {}", w["name"].as_str().unwrap_or(""), w["role"].as_str().unwrap_or(""))).collect();
                return Ok(if lines.is_empty() { "No workers yet.".into() } else { lines.join("\n") });
            }
            let r = b.call("workerAsk", vec![json!(s("name")), json!(s("task")), json!(true)]).await?;
            Ok(report(&wait(b, r["runId"].as_str().unwrap_or(""), 600).await?))
        }
        other => bail!("Ocadox has no tool {other}."),
    }
}

/// Answer one JSON-RPC message (None for notifications).
pub async fn handle(b: &Backend, msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let result = match msg["method"].as_str().unwrap_or("") {
        "initialize" => Ok(json!({"protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"), "capabilities": {"tools": {}}, "serverInfo": {"name": "ocadox", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Ocadox runs coding and making tasks on the user's own local models. Use ocadox_task for work, ocadox_ask for questions. Task changes wait in a copy until ocadox_merge."})),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = msg["params"]["arguments"].clone();
            Ok(match call(b, name, &args).await {
                Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
                Err(e) => json!({"content": [{"type": "text", "text": e.to_string()}], "isError": true}),
            })
        }
        m => Err(json!({"code": -32601, "message": format!("Ocadox doesn't do {m}.")})),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

/// Serve MCP over stdin and stdout until stdin closes.
pub async fn serve_stdio(b: Backend) -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(reply) = handle(&b, &msg).await {
            out.write_all(format!("{reply}\n").as_bytes()).await?;
            out.flush().await?;
        }
    }
    Ok(())
}
