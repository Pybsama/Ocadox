//! A minimal Model Context Protocol client over stdio (JSON-RPC, one message
//! per line). Tools from each server show up to agents as "<server>.<tool>".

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

pub struct McpClient {
    pub name: String,
    pub when: Vec<String>,
    pub max_tools: usize,
    tools: Mutex<Vec<Value>>,
    io: tokio::sync::Mutex<Option<Io>>,
}

impl McpClient {
    pub async fn start(spec: &McpServerSpec, cwd: &str) -> Result<Self> {
        let mut cmd = tokio::process::Command::new(&spec.command);
        crate::proc::no_window(&mut cmd);
        let env: Vec<(String, String)> = spec.env.iter().map(|(k, v)| (k.clone(), crate::connections::resolve(v))).collect();
        cmd.args(&spec.args).envs(env).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| anyhow!("couldn't start {}: {e}", spec.command))?;
        let stdin = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let me = Self { name: spec.name.clone(), when: spec.when.clone(), max_tools: spec.max_tools, tools: Mutex::new(vec![]), io: tokio::sync::Mutex::new(Some(Io { stdin, lines, _child: child, next_id: 0 })) };
        me.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "lobe", "version": env!("CARGO_PKG_VERSION")}})).await?;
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
        let mut g = self.io.lock().await;
        let io = g.as_mut().ok_or_else(|| anyhow!("MCP server {} isn't running", self.name))?;
        io.stdin.write_all(format!("{}\n", json!({"jsonrpc": "2.0", "method": method})).as_bytes()).await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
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
