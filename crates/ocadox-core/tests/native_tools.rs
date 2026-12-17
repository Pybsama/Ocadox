//! Native tool calling against fake model servers that speak Ollama's and
//! OpenAI's streaming formats, and a whole agent run driven by tool calls.

use ocadox_core::backends::{Backend, ChatOpts};
#[cfg(unix)]
use ocadox_core::{Config, Engine};
use serde_json::{json, Value};
#[cfg(unix)]
use std::process::Command;
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A tiny HTTP server: answers each POST with the next scripted body, and keeps
/// the request bodies it received.
async fn fake_server(replies: Vec<(String, String)>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(vec![]));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        let mut i = 0;
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let mut buf = vec![];
            let mut tmp = [0u8; 65536];
            // Read headers, then the body by Content-Length.
            let (head_end, len) = loop {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break (0, 0);
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                    let len = head.lines().find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                    break (p + 4, len);
                }
            };
            while buf.len() < head_end + len {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let head = String::from_utf8_lossy(&buf[..head_end.saturating_sub(4)]).to_string();
            let body: Value = serde_json::from_slice(&buf[head_end..]).unwrap_or(Value::Null);
            let is_chat = head.starts_with("POST") && (head.contains("/api/chat") || head.contains("/chat/completions"));
            let (ctype, reply) = if is_chat {
                seen2.lock().unwrap().push(body);
                let r = replies.get(i).cloned().unwrap_or_else(|| replies.last().cloned().unwrap());
                i += 1;
                r
            } else if head.contains("/api/tags") {
                ("application/json".to_string(), json!({"models": [{"name": "fake:latest"}]}).to_string())
            } else if head.contains("/v1/models") {
                ("application/json".to_string(), json!({"data": [{"id": "fake"}]}).to_string())
            } else {
                ("application/json".to_string(), "{}".to_string())
            };
            let resp = format!("HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}", reply.len());
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    (url, seen)
}

fn ndjson(lines: &[Value]) -> (String, String) {
    ("application/x-ndjson".into(), lines.iter().map(|l| l.to_string() + "\n").collect())
}

fn sse(events: &[Value]) -> (String, String) {
    ("text/event-stream".into(), events.iter().map(|e| format!("data: {e}\n\n")).collect::<String>() + "data: [DONE]\n\n")
}

fn model(backend: &str) -> ocadox_core::config::ModelSpec {
    serde_json::from_value(json!({"id": "coder", "backend": backend, "model": "fake", "file_gb": 1.0, "skills": {"code": 90, "reason": 80, "plan": 70, "fast": 60}})).unwrap()
}

#[tokio::test]
async fn ollama_tool_calls_round_trip() {
    let (url, seen) = fake_server(vec![ndjson(&[
        json!({"message": {"role": "assistant", "content": "", "tool_calls": [
            {"function": {"name": "read", "arguments": {"path": "a.txt"}}},
            {"function": {"name": "grep", "arguments": {"pattern": "x"}}}
        ]}, "done": false}),
        json!({"message": {"role": "assistant", "content": ""}, "done": true, "eval_count": 7}),
    ])])
    .await;
    let spec = serde_json::from_value(json!({"id": "ol", "kind": "ollama", "url": url})).unwrap();
    let b = Backend::new(&spec, Default::default());
    let tools = json!([{"type": "function", "function": {"name": "read", "description": "Read a file", "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}}}]);
    // A previous turn in Ocadox's (OpenAI-shaped) history, to check it's converted for Ollama.
    let history = vec![
        json!({"role": "user", "content": "go"}),
        json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c0", "type": "function", "function": {"name": "glob", "arguments": "{\"pattern\":\"*.rs\"}"}}]}),
        json!({"role": "tool", "tool_call_id": "c0", "name": "glob", "content": "src/main.rs"}),
    ];
    let r = b.chat(&model("ol"), &history, ChatOpts { tools: Some(tools), ..Default::default() }).await.unwrap();
    assert_eq!(r.tool_calls.len(), 2, "two calls in one turn");
    assert_eq!(r.tool_calls[0].name, "read");
    assert_eq!(r.tool_calls[0].args["path"], "a.txt");
    let sent = seen.lock().unwrap()[0].clone();
    assert!(sent["tools"].is_array(), "tools offered natively");
    assert!(sent.get("format").is_none(), "no JSON-shape constraint alongside tools");
    assert_eq!(sent["messages"][1]["tool_calls"][0]["function"]["arguments"]["pattern"], "*.rs", "arguments as an object for Ollama");
    assert_eq!(sent["messages"][2]["tool_name"], "glob", "tool results carry their tool's name");
}

#[tokio::test]
async fn openai_streamed_tool_call_pieces_are_joined() {
    let (url, seen) = fake_server(vec![sse(&[
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_a", "function": {"name": "edit", "arguments": "{\"path\": \"a.rs\", "}}]}}]}),
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "\"oldString\": \"x\", \"newString\": \"y\"}"}}]}}]}),
        json!({"choices": [{"delta": {"tool_calls": [{"index": 1, "id": "call_b", "function": {"name": "shell", "arguments": "{\"command\": \"cargo test\"}"}}]}}]}),
    ])])
    .await;
    let spec = serde_json::from_value(json!({"id": "vl", "kind": "openai", "url": url})).unwrap();
    let b = Backend::new(&spec, Default::default());
    let history = vec![json!({"role": "user", "content": "go"}), json!({"role": "tool", "tool_call_id": "c0", "name": "read", "content": "x"})];
    let r = b.chat(&model("vl"), &history, ChatOpts { tools: Some(json!([])), ..Default::default() }).await.unwrap();
    assert_eq!(r.tool_calls.len(), 2);
    assert_eq!(r.tool_calls[0].id, "call_a");
    assert_eq!(r.tool_calls[0].args["newString"], "y", "argument pieces joined");
    assert_eq!(r.tool_calls[1].name, "shell");
    let sent = seen.lock().unwrap()[0].clone();
    assert!(sent["messages"][1].get("name").is_none(), "OpenAI-style servers don't get a name on tool results");
}

#[cfg(unix)]
fn repo() -> String {
    let d = std::env::temp_dir().join(format!("ocadox-native-{:08x}", rand::random::<u32>()));
    std::fs::create_dir_all(&d).unwrap();
    let sh = |args: &[&str]| assert!(Command::new("git").args(args).current_dir(&d).output().unwrap().status.success());
    sh(&["init", "-q"]);
    std::fs::write(d.join("greet.py"), "def greet(name):\n    return \u{201C}hi\u{201D} + name\n").unwrap();
    sh(&["add", "."]);
    sh(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
    d.to_string_lossy().into_owned()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_run_driven_by_native_tool_calls() {
    // Turn 1: read and grep at once. Turn 2: an edit whose oldString uses
    // plain quotes where the file has curly ones (forgiven). Turn 3: a plain
    // answer, which ends the run.
    let (url, seen) = fake_server(vec![
        ndjson(&[json!({"message": {"role": "assistant", "content": "", "tool_calls": [
            {"function": {"name": "read", "arguments": {"path": "greet.py"}}},
            {"function": {"name": "grep", "arguments": {"pattern": "greet", "include": "*.py"}}}
        ]}, "done": true})]),
        ndjson(&[json!({"message": {"role": "assistant", "content": "", "tool_calls": [
            {"function": {"name": "edit", "arguments": {"path": "greet.py", "oldString": "return \"hi\" + name", "newString": "return \"hello, \" + name"}}}
        ]}, "done": true})]),
        ndjson(&[json!({"message": {"role": "assistant", "content": "Changed the greeting to \"hello, \"."}, "done": true})]),
    ])
    .await;
    let ws = repo();
    let raw = json!({
        "default_style": "agent",
        "backends": [{"id": "ol", "kind": "ollama", "url": url}],
        "models": [{"id": "coder", "backend": "ol", "model": "fake", "file_gb": 1.0, "skills": {"code": 90, "reason": 80, "plan": 70, "fast": 60, "vision": 10}}],
        "routing": "scores",
        "governor": {"vram_budget_gb": 20},
        "sandbox": {"approval": "auto", "worktrees": true},
        "look": {"enabled": false},
        "checker": {"commands": []},
    });
    let e = Engine::new(Config::from_json(raw, None, Some(&ws)).unwrap(), false);
    e.start();
    e.refresh_availability().await;
    let run = e.start_run_opts("say hello instead of hi", Default::default()).unwrap();
    for _ in 0..300 {
        if !run.active() && run.receipt.lock().unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
    let edited = std::fs::read_to_string(std::path::Path::new(&run.sandbox.root()).join("greet.py")).unwrap();
    assert!(edited.contains("return \"hello, \" + name"), "{edited}");
    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    // Second request carries both results of the first turn, paired by tool name.
    let msgs = reqs[1]["messages"].as_array().unwrap();
    let results: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "tool").collect();
    assert_eq!(results.len(), 2);
    assert!(results[0]["content"].as_str().unwrap().contains("1: def greet(name):"), "read numbers lines");
    assert!(results[1]["content"].as_str().unwrap().contains("greet.py:1:"), "grep gives path:line");
    let summary = run.board.lock().unwrap().steps[0].summary.clone().unwrap_or_default();
    assert!(summary.contains("hello"), "the plain answer is the summary: {summary}");
}
