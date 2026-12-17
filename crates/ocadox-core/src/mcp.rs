//! A minimal Model Context Protocol client, over stdio (a program on your
//! computer, one JSON-RPC message per line) or Streamable HTTP (a hosted
//! server: JSON-RPC posted to its address, replies as JSON or server-sent
//! events). Tools from each server show up to agents as "<server>.<tool>".

use crate::config::McpServerSpec;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

struct Io {
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    _child: Child,
    next_id: u64,
}

struct Http {
    url: String,
    headers: Vec<(String, String)>,
    /// Signed in through the browser (oauth.rs): the connection's name.
    oauth: Option<String>,
    session: Option<String>,
    client: reqwest::Client,
    next_id: u64,
}

pub struct McpClient {
    pub name: String,
    pub when: Vec<String>,
    pub max_tools: usize,
    /// A hosted server (its data goes online).
    pub hosted: bool,
    tools: Mutex<Vec<Value>>,
    io: tokio::sync::Mutex<Option<Io>>,
    http: tokio::sync::Mutex<Option<Http>>,
}

/// The JSON-RPC message for `id` in a Streamable HTTP reply: plain JSON, or
/// server-sent events with one message per `data:` block.
fn http_reply(body: &str, id: u64) -> Option<Value> {
    let t = body.trim_start();
    if t.starts_with('{') || t.starts_with('[') {
        let v: Value = serde_json::from_str(t).ok()?;
        return match v {
            Value::Array(a) => a.into_iter().find(|m| m["id"].as_u64() == Some(id)),
            m => Some(m),
        };
    }
    for event in body.split("\n\n") {
        let data: String = event.lines().filter_map(|l| l.strip_prefix("data:")).map(|d| d.trim_start()).collect::<Vec<_>>().join("\n");
        if let Ok(m) = serde_json::from_str::<Value>(&data) {
            if m["id"].as_u64() == Some(id) {
                return Some(m);
            }
        }
    }
    None
}

impl McpClient {
    pub async fn start(spec: &McpServerSpec, cwd: &str) -> Result<Self> {
        Self::start_with(spec, cwd, false).await
    }

    /// `offline`: refuse hosted servers.
    pub async fn start_with(spec: &McpServerSpec, cwd: &str, offline: bool) -> Result<Self> {
        if !spec.url.is_empty() {
            crate::net::check(offline, &spec.url, "hosted MCP servers")?;
            let oauth = spec.headers.values().find_map(|v| v.strip_prefix("oauth:").map(String::from));
            let headers = spec.headers.iter().filter(|(_, v)| !v.starts_with("oauth:")).map(|(k, v)| (k.clone(), crate::connections::resolve(v))).collect();
            let http = Http { url: spec.url.clone(), headers, oauth, session: None, client: reqwest::Client::builder().timeout(Duration::from_secs(90)).build()?, next_id: 0 };
            let me = Self { name: spec.name.clone(), when: spec.when.clone(), max_tools: spec.max_tools, hosted: true, tools: Mutex::new(vec![]), io: tokio::sync::Mutex::new(None), http: tokio::sync::Mutex::new(Some(http)) };
            return me.init().await;
        }
        if spec.command.is_empty() {
            bail!("{} needs a command to run or a url.", spec.name);
        }
        let mut cmd = tokio::process::Command::new(&spec.command);
        crate::proc::no_window(&mut cmd);
        let env: Vec<(String, String)> = spec.env.iter().map(|(k, v)| (k.clone(), crate::connections::resolve(v))).collect();
        cmd.args(&spec.args).envs(env).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| anyhow!("couldn't start {}: {e}", spec.command))?;
        let stdin = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let me = Self { name: spec.name.clone(), when: spec.when.clone(), max_tools: spec.max_tools, hosted: false, tools: Mutex::new(vec![]), io: tokio::sync::Mutex::new(Some(Io { stdin, lines, _child: child, next_id: 0 })), http: tokio::sync::Mutex::new(None) };
        me.init().await
    }

    async fn init(self) -> Result<Self> {
        let me = self;
        me.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "ocadox", "version": env!("CARGO_PKG_VERSION")}})).await?;
        me.notify("notifications/initialized").await?;
        let list = me.request("tools/list", json!({})).await?;
        *me.tools.lock().unwrap() = list["tools"].as_array().cloned().unwrap_or_default();
        Ok(me)
    }

    pub fn tools(&self) -> Vec<Value> {
        self.tools.lock().unwrap().clone()
    }

    pub async fn call(&self, tool: &str, args: &Map<String, Value>) -> Result<String> {
        let r = self.request("tools/call", json!({"name": tool, "arguments": args})).await?;
        let text: Vec<String> = r["content"]
            .as_array()
            .map(|a| a.iter().map(|c| if c["type"] == "text" { c["text"].as_str().unwrap_or("").to_string() } else { format!("[{}]", c["type"].as_str().unwrap_or("content")) }).collect())
            .unwrap_or_default();
        let out = text.join("\n");
        if r["isError"].as_bool().unwrap_or(false) {
            bail!(if out.is_empty() { "The MCP tool reported an error.".to_string() } else { out });
        }
        Ok(out)
    }

    async fn notify(&self, method: &str) -> Result<()> {
        if let Some(h) = self.http.lock().await.as_mut() {
            let mut req = h.client.post(&h.url).header("Accept", "application/json, text/event-stream").header("MCP-Protocol-Version", "2025-06-18");
            for (k, v) in &h.headers {
                req = req.header(k, v);
            }
            if let Some(sid) = &h.session {
                req = req.header("Mcp-Session-Id", sid);
            }
            if let Some(n) = &h.oauth {
                req = req.bearer_auth(crate::oauth::token(n, false).await?);
            }
            req.json(&json!({"jsonrpc": "2.0", "method": method})).send().await?;
            return Ok(());
        }
        let mut g = self.io.lock().await;
        let io = g.as_mut().ok_or_else(|| anyhow!("MCP server {} isn't running", self.name))?;
        io.stdin.write_all(format!("{}\n", json!({"jsonrpc": "2.0", "method": method})).as_bytes()).await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        if let Some(h) = self.http.lock().await.as_mut() {
            h.next_id += 1;
            let id = h.next_id;
            let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            let mut renewed = false;
            let r = loop {
                let mut req = h.client.post(&h.url).header("Accept", "application/json, text/event-stream").header("MCP-Protocol-Version", "2025-06-18");
                for (k, v) in &h.headers {
                    req = req.header(k, v);
                }
                if let Some(sid) = &h.session {
                    req = req.header("Mcp-Session-Id", sid);
                }
                if let Some(n) = &h.oauth {
                    req = req.bearer_auth(crate::oauth::token(n, renewed).await?);
                }
                let r = req.json(&body).send().await.map_err(|e| anyhow!("Couldn't reach {}: {e}", self.name))?;
                // A turned-down sign-in token: renew it once.
                if r.status().as_u16() == 401 && h.oauth.is_some() && !renewed {
                    renewed = true;
                    continue;
                }
                break r;
            };
            if let Some(sid) = r.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
                h.session = Some(sid.to_string());
            }
            let status = r.status();
            let body = r.text().await?;
            if status.as_u16() == 401 && h.oauth.is_none() && !h.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")) {
                bail!("{} needs you to sign in (401).", self.name);
            }
            if status.as_u16() == 401 || status.as_u16() == 403 {
                bail!("{} turned the sign-in down ({status}). Check the token or sign in again, and that it has the access this needs.", self.name);
            }
            if !status.is_success() {
                bail!("{} answered {status}: {}", self.name, body.chars().take(200).collect::<String>());
            }
            let msg = http_reply(&body, id).ok_or_else(|| anyhow!("{} sent a reply Ocadox couldn't read.", self.name))?;
            if let Some(e) = msg.get("error") {
                bail!("{}", e["message"].as_str().unwrap_or("error"));
            }
            return Ok(msg["result"].clone());
        }
        let mut g = self.io.lock().await;
        let io = g.as_mut().ok_or_else(|| anyhow!("MCP server {} isn't running", self.name))?;
        io.next_id += 1;
        let id = io.next_id;
        io.stdin.write_all(format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).as_bytes()).await?;
        io.stdin.flush().await?;
        loop {
            let line = tokio::time::timeout(Duration::from_secs(60), io.lines.next_line())
                .await
                .map_err(|_| anyhow!("No reply to {method}."))??
                .ok_or_else(|| anyhow!("MCP server {} exited.", self.name))?;
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            if msg["id"].as_u64() != Some(id) {
                continue; // notifications or logs
            }
            if let Some(e) = msg.get("error") {
                bail!("{}", e["message"].as_str().unwrap_or("error"));
            }
            return Ok(msg["result"].clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_json_and_event_stream_replies() {
        assert_eq!(http_reply(r#"{"jsonrpc":"2.0","id":3,"result":{"ok":true}}"#, 3).unwrap()["result"]["ok"], true);
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{\"tools\":[]}}\n\n";
        assert!(http_reply(sse, 4).unwrap()["result"]["tools"].is_array());
        assert!(http_reply(sse, 5).is_none());
    }
}
