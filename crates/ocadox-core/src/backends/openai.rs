//! OpenAI-compatible servers: llama.cpp's llama-server, Ollama, vLLM,
//! LM Studio, or llama-swap in front of several llama-servers.
//!
//!   ollama     – load/unload with keep_alive on /api/generate
//!   llama-swap – models load on first request; GET /unload frees them
//!   llamacpp   – one model per server; LoRA adapters via POST /lora-adapters
//!   openai     – anything else; load/unload are no-ops

use super::{ChatOpts, ChatResult, ToolCall};
use crate::config::{BackendSpec, ModelSpec};
use anyhow::{anyhow, bail, Result};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub struct OpenAiBackend {
    spec: BackendSpec,
    http: reqwest::Client,
    offline: crate::net::Switch,
}

impl OpenAiBackend {
    pub fn new(spec: BackendSpec, offline: crate::net::Switch) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(900))
            .build()
            .expect("http client");
        Self { spec, http, offline }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.spec.url.trim_end_matches('/'), path)
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut r = self.http.request(method, self.url(path));
        if let Some(k) = &self.spec.api_key {
            r = r.bearer_auth(k);
        }
        r
    }

    pub async fn chat(&self, model: &ModelSpec, messages: &[Value], opts: ChatOpts) -> Result<ChatResult> {
        crate::net::model_server(&self.spec.url, self.offline.load(std::sync::atomic::Ordering::SeqCst))?;
        if self.spec.kind == "ollama" {
            return self.chat_ollama(model, messages, opts).await;
        }
        // Ocadox keeps a tool's name on its result message for Ollama; OpenAI-style servers don't take it.
        let msgs: Vec<Value> = messages
            .iter()
            .map(|m| {
                let mut m = m.clone();
                if m["role"] == "tool" {
                    if let Some(o) = m.as_object_mut() {
                        o.remove("name");
                    }
                }
                m
            })
            .collect();
        let mut body = json!({
            "model": model.model,
            "messages": msgs,
            "stream": true,
            "temperature": opts.temperature.unwrap_or(0.2),
        });
        if let Some(n) = opts.max_tokens {
            body["max_tokens"] = json!(n);
        }
        if opts.logprobs {
            body["logprobs"] = json!(true);
        }
        if let Some(tools) = &opts.tools {
            body["tools"] = tools.clone();
        } else if let (Some(schema), true) = (&opts.schema, model.constrained) {
            body["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "reply", "strict": true, "schema": schema}});
        }

        let start = Instant::now();
        let resp = self
            .req(reqwest::Method::POST, "/v1/chat/completions")
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow!(unreachable_msg(&self.spec.kind, &self.spec.url, &e.to_string())))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!(http_msg(&self.spec.kind, &self.spec.id, status.as_u16(), &text, &model.model));
        }

        let mut stream = resp.bytes_stream();
        let mut buf = String::new();
        let mut text = String::new();
        let mut tokens = 0u64;
        let mut logprobs: Vec<(String, f64)> = vec![];
        // Streamed tool calls arrive in pieces, keyed by index.
        let mut partial: std::collections::BTreeMap<u64, (String, String, String)> = Default::default();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| anyhow!("{}: {e}", self.spec.id))?;
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(nl) = buf.find('\n') {
                let line = buf[..nl].trim().to_string();
                buf.drain(..=nl);
                let Some(data) = line.strip_prefix("data:") else { continue };
                let data = data.trim();
                if data == "[DONE]" {
                    continue;
                }
                let Ok(j) = serde_json::from_str::<Value>(data) else { continue };
                for tc in j["choices"][0]["delta"]["tool_calls"].as_array().into_iter().flatten() {
                    let e = partial.entry(tc["index"].as_u64().unwrap_or(0)).or_default();
                    if let Some(id) = tc["id"].as_str() {
                        e.0 = id.to_string();
                    }
                    if let Some(n) = tc["function"]["name"].as_str() {
                        e.1.push_str(n);
                    }
                    if let Some(a) = tc["function"]["arguments"].as_str() {
                        e.2.push_str(a);
                    }
                }
                if let Some(d) = j["choices"][0]["delta"]["content"].as_str() {
                    if !d.is_empty() {
                        text.push_str(d);
                        tokens += 1;
                        if let Some(f) = &opts.on_token {
                            f(d);
                        }
                    }
                }
                if let Some(lp) = j["choices"][0]["logprobs"]["content"].as_array() {
                    for t in lp {
                        if let (Some(tok), Some(p)) = (t["token"].as_str(), t["logprob"].as_f64()) {
                            logprobs.push((tok.to_string(), p));
                        }
                    }
                }
                if let Some(n) = j["usage"]["completion_tokens"].as_u64() {
                    tokens = n;
                }
            }
        }
        let tool_calls = partial
            .into_values()
            .filter(|(_, n, _)| !n.is_empty())
            .enumerate()
            .map(|(i, (id, name, args))| ToolCall { id: if id.is_empty() { format!("call_{i}") } else { id }, name, args: parse_args(&args) })
            .collect();
        Ok(ChatResult { text, tokens, seconds: start.elapsed().as_secs_f64(), logprobs, tool_calls })
    }

    /// Ollama's own chat API. Its OpenAI-compatible endpoint ignores num_ctx,
    /// so a model asked for there runs at the server default (often 4096
    /// tokens), which silently cuts off an agent's prompt. The native API
    /// takes num_ctx per request.
    async fn chat_ollama(&self, model: &ModelSpec, messages: &[Value], opts: ChatOpts) -> Result<ChatResult> {
        let msgs: Vec<Value> = messages.iter().map(to_ollama_message).collect();
        let mut options = json!({"num_ctx": model.ctx, "temperature": opts.temperature.unwrap_or(0.2)});
        if let Some(n) = opts.max_tokens {
            options["num_predict"] = json!(n);
        }
        let mut body = json!({"model": model.model, "messages": msgs, "stream": true, "options": options, "keep_alive": keep_alive(model)});
        if let Some(tools) = &opts.tools {
            body["tools"] = tools.clone();
        } else if let (Some(schema), true) = (&opts.schema, model.constrained) {
            body["format"] = schema.clone();
        }
        if opts.logprobs {
            body["logprobs"] = json!(true);
        }
        let start = Instant::now();
        let resp = self.req(reqwest::Method::POST, "/api/chat").json(&body).send().await.map_err(|e| anyhow!(unreachable_msg(&self.spec.kind, &self.spec.url, &e.to_string())))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!(http_msg(&self.spec.kind, &self.spec.id, status.as_u16(), &text, &model.model));
        }
        let mut stream = resp.bytes_stream();
        let mut buf = String::new();
        let mut text = String::new();
        let mut tokens = 0u64;
        let mut logprobs: Vec<(String, f64)> = vec![];
        let mut tool_calls: Vec<ToolCall> = vec![];
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| anyhow!("{}: {e}", self.spec.id))?;
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(nl) = buf.find('\n') {
                let line = buf[..nl].trim().to_string();
                buf.drain(..=nl);
                let Ok(j) = serde_json::from_str::<Value>(&line) else { continue };
                for tc in j["message"]["tool_calls"].as_array().into_iter().flatten() {
                    let name = tc["function"]["name"].as_str().unwrap_or("").to_string();
                    if name.is_empty() {
                        continue;
                    }
                    let args = match &tc["function"]["arguments"] {
                        Value::String(s) => parse_args(s),
                        v => v.clone(),
                    };
                    let id = tc["id"].as_str().map(String::from).unwrap_or_else(|| format!("call_{}", tool_calls.len()));
                    tool_calls.push(ToolCall { id, name, args });
                }
                if let Some(e) = j["error"].as_str() {
                    bail!(http_msg(&self.spec.kind, &self.spec.id, 500, e, &model.model));
                }
                if let Some(d) = j["message"]["content"].as_str() {
                    if !d.is_empty() {
                        text.push_str(d);
                        tokens += 1;
                        if let Some(f) = &opts.on_token {
                            f(d);
                        }
                    }
                }
                for t in j["logprobs"].as_array().into_iter().flatten() {
                    if let (Some(tok), Some(p)) = (t["token"].as_str(), t["logprob"].as_f64()) {
                        logprobs.push((tok.to_string(), p));
                    }
                }
                if j["done"] == true {
                    if let Some(n) = j["eval_count"].as_u64() {
                        tokens = n;
                    }
                }
            }
        }
        Ok(ChatResult { text, tokens, seconds: start.elapsed().as_secs_f64(), logprobs, tool_calls })
    }

    pub async fn list_models(&self) -> Result<Vec<String>> {
        crate::net::model_server(&self.spec.url, self.offline.load(std::sync::atomic::Ordering::SeqCst))?;
        let r = self
            .req(reqwest::Method::GET, "/v1/models")
            .timeout(Duration::from_secs(4))
            .send()
            .await
            .map_err(|e| anyhow!("{}: {e}", self.spec.id))?;
        if !r.status().is_success() {
            bail!("{} returned {}", self.spec.id, r.status());
        }
        let j: Value = r.json().await?;
        Ok(j["data"].as_array().map(|a| a.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect()).unwrap_or_default())
    }

    pub async fn load(&self, model: &ModelSpec) -> Result<()> {
        crate::net::model_server(&self.spec.url, self.offline.load(std::sync::atomic::Ordering::SeqCst))?;
        match self.spec.kind.as_str() {
            "ollama" => {
                self.post("/api/generate", json!({"model": model.model, "keep_alive": keep_alive(model), "options": {"num_ctx": model.ctx}})).await?;
            }
            "llama-swap" => {
                // llama-swap starts the right llama-server on the first request; one token warms it.
                self.post("/v1/chat/completions", json!({"model": model.model, "messages": [{"role": "user", "content": "hi"}], "max_tokens": 1})).await?;
            }
            _ => {}
        }
        Ok(())
    }

    pub async fn unload(&self, model: &ModelSpec) -> Result<()> {
        crate::net::model_server(&self.spec.url, self.offline.load(std::sync::atomic::Ordering::SeqCst))?;
        match self.spec.kind.as_str() {
            "ollama" => {
                self.post("/api/generate", json!({"model": model.model, "keep_alive": 0})).await?;
            }
            "llama-swap" => {
                let _ = self.req(reqwest::Method::GET, "/unload").send().await;
            }
            _ => {}
        }
        Ok(())
    }

    pub async fn slot(&self, model: &ModelSpec, action: &str, filename: &str) -> Result<()> {
        crate::net::model_server(&self.spec.url, self.offline.load(std::sync::atomic::Ordering::SeqCst))?;
        let path = match self.spec.kind.as_str() {
            "llamacpp" => format!("/slots/0?action={action}"),
            // llama-swap passes /upstream/<model>/... straight to that model's llama-server.
            "llama-swap" => format!("/upstream/{}/slots/0?action={action}", model.model),
            _ => bail!("{} can't save prompt caches; only llama.cpp can.", self.spec.id),
        };
        let r = self.req(reqwest::Method::POST, &path).json(&json!({"filename": filename})).send().await.map_err(|e| anyhow!("{}: {e}", self.spec.id))?;
        if !r.status().is_success() {
            bail!("{} couldn't {action} the prompt cache ({}). Start llama-server with --slot-save-path.", self.spec.id, r.status());
        }
        Ok(())
    }

    pub async fn set_adapters(&self, model: &ModelSpec, scales: &[(u32, f64)]) -> Result<()> {
        crate::net::model_server(&self.spec.url, self.offline.load(std::sync::atomic::Ordering::SeqCst))?;
        if self.spec.kind != "llamacpp" && self.spec.kind != "llama-swap" {
            return Ok(());
        }
        let payload: Vec<Value> = model
            .adapters
            .iter()
            .map(|a| json!({"id": a.index, "scale": scales.iter().find(|(i, _)| *i == a.index).map(|x| x.1).unwrap_or(0.0)}))
            .collect();
        self.post("/lora-adapters", Value::Array(payload)).await?;
        Ok(())
    }

    pub async fn complete(&self, model: &ModelSpec, prefix: &str, suffix: &str, max_tokens: u32) -> Result<String> {
        crate::net::model_server(&self.spec.url, self.offline.load(std::sync::atomic::Ordering::SeqCst))?;
        let (path, body) = match self.spec.kind.as_str() {
            "ollama" => (
                "/api/generate".to_string(),
                json!({"model": model.model, "prompt": prefix, "suffix": suffix, "stream": false, "keep_alive": keep_alive(model),
                       "options": {"num_ctx": model.ctx.min(8192), "num_predict": max_tokens, "temperature": 0.2}}),
            ),
            "llamacpp" => ("/infill".to_string(), json!({"input_prefix": prefix, "input_suffix": suffix, "n_predict": max_tokens, "temperature": 0.2})),
            "llama-swap" => (format!("/upstream/{}/infill", model.model), json!({"input_prefix": prefix, "input_suffix": suffix, "n_predict": max_tokens, "temperature": 0.2})),
            _ => ("/v1/completions".to_string(), json!({"model": model.model, "prompt": prefix, "suffix": suffix, "max_tokens": max_tokens, "temperature": 0.2})),
        };
        let r = self.req(reqwest::Method::POST, &path).json(&body).timeout(Duration::from_secs(20)).send().await.map_err(|e| anyhow!("{}: {e}", self.spec.id))?;
        if !r.status().is_success() {
            bail!("{} couldn't complete with {}: {}", self.spec.id, model.model, r.status());
        }
        let j: Value = r.json().await?;
        Ok(j["response"].as_str().or_else(|| j["content"].as_str()).or_else(|| j["choices"][0]["text"].as_str()).unwrap_or("").to_string())
    }

    pub async fn embed(&self, model: &str, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        crate::net::model_server(&self.spec.url, self.offline.load(std::sync::atomic::Ordering::SeqCst))?;
        let r = self
            .req(reqwest::Method::POST, "/v1/embeddings")
            .json(&json!({"model": model, "input": texts}))
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|e| anyhow!("{}: {e}", self.spec.id))?;
        if !r.status().is_success() {
            bail!("{} couldn't embed with {model}: {}", self.spec.id, r.status());
        }
        let j: Value = r.json().await?;
        let mut rows: Vec<(usize, Vec<f32>)> = j["data"]
            .as_array()
            .map(|a| {
                a.iter()
                    .enumerate()
                    .map(|(i, d)| (d["index"].as_u64().map(|x| x as usize).unwrap_or(i), d["embedding"].as_array().map(|v| v.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect()).unwrap_or_default()))
                    .collect()
            })
            .unwrap_or_default();
        rows.sort_by_key(|r| r.0);
        Ok(rows.into_iter().map(|r| r.1).collect())
    }

    async fn post(&self, path: &str, body: Value) -> Result<String> {
        let r = self
            .req(reqwest::Method::POST, path)
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow!("{}: {e}", self.spec.id))?;
        Ok(r.text().await.unwrap_or_default())
    }
}

/// OpenAI-style message (content as text or parts) to Ollama's shape
/// (text content plus a list of base64 images).
/// A tool call's arguments as JSON, repairing what small models get wrong.
fn parse_args(s: &str) -> Value {
    if s.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(s).ok().or_else(|| crate::repair::json(s).ok().map(|r| r.value)).unwrap_or_else(|| json!({}))
}

fn to_ollama_message(m: &Value) -> Value {
    let role = m["role"].clone();
    // Ocadox keeps messages in OpenAI's shape; Ollama wants arguments as objects and the tool's name on results.
    if role == "assistant" {
        if let Some(calls) = m["tool_calls"].as_array() {
            let calls: Vec<Value> = calls
                .iter()
                .map(|c| {
                    let a = &c["function"]["arguments"];
                    let args = a.as_str().map(parse_args).unwrap_or_else(|| a.clone());
                    json!({"function": {"name": c["function"]["name"], "arguments": args}})
                })
                .collect();
            return json!({"role": "assistant", "content": m["content"].as_str().unwrap_or(""), "tool_calls": calls});
        }
    }
    if role == "tool" {
        return json!({"role": "tool", "content": m["content"].as_str().unwrap_or(""), "tool_name": m["name"]});
    }
    match &m["content"] {
        Value::Array(parts) => {
            let mut text = vec![];
            let mut images = vec![];
            for p in parts {
                match p["type"].as_str() {
                    Some("text") => text.push(p["text"].as_str().unwrap_or("").to_string()),
                    Some("image_url") => {
                        let url = p["image_url"]["url"].as_str().unwrap_or("");
                        images.push(json!(url.split_once("base64,").map(|x| x.1).unwrap_or(url)));
                    }
                    _ => {}
                }
            }
            let mut o = json!({"role": role, "content": text.join("\n")});
            if !images.is_empty() {
                o["images"] = json!(images);
            }
            o
        }
        c => json!({"role": role, "content": c.as_str().unwrap_or("")}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ollama_messages() {
        let m = json!({"role": "user", "content": [{"type": "text", "text": "look"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}}]});
        let o = to_ollama_message(&m);
        assert_eq!(o["content"], "look");
        assert_eq!(o["images"][0], "QUJD");
        assert_eq!(to_ollama_message(&json!({"role": "system", "content": "hi"}))["content"], "hi");
    }
}

/// What to do when the model server can't be reached at all.
pub fn unreachable_msg(kind: &str, url: &str, raw: &str) -> String {
    let start = match kind {
        "ollama" => "Start Ollama (open the Ollama app, or run `ollama serve`)",
        "llama-swap" => "Start llama-swap",
        "llamacpp" => "Start llama-server",
        _ => "Start your model server",
    };
    if raw.contains("timed out") || raw.contains("operation timed out") {
        return format!("The model server at {url} stopped answering. It may still be loading a big model; wait a moment or restart it, then try again.");
    }
    format!("Nothing is answering at {url}. {start}, then try again. (Improve > Set up models finds running servers.)")
}

/// An error reply from the model server, said plainly with the fix.
pub fn http_msg(kind: &str, backend: &str, status: u16, body: &str, model: &str) -> String {
    let b = body.to_lowercase();
    let short: String = body.trim().chars().take(240).collect();
    if b.contains("out of memory") || b.contains("cuda error") || b.contains("requires more system memory") || b.contains("failed to allocate") || b.contains("not enough memory") || b.contains("insufficient memory") {
        return format!("{model} didn't fit in memory. Lower its context (ctx) in the model's settings, set it to a smaller quant, or turn on a smaller model for this kind of work. ({short})");
    }
    if status == 404 || (b.contains("model") && (b.contains("not found") || b.contains("no such") || b.contains("try pulling"))) {
        return if kind == "ollama" {
            format!("Ollama doesn't have {model} downloaded. Run `ollama pull {model}`, or use Improve > Set up models.")
        } else {
            format!("{backend} doesn't know a model called {model}. Check the name in ocadox.config.json matches what the server lists.")
        };
    }
    if b.contains("context") && (b.contains("exceed") || b.contains("too long") || b.contains("too large")) {
        return format!("The conversation got longer than {model}'s context. Raise its ctx if it fits, or let compaction run sooner. ({short})");
    }
    if status == 401 || status == 403 {
        return format!("{backend} refused the request ({status}). If it needs an API key, set api_key for that backend in ocadox.config.json.");
    }
    format!("{backend} returned an error ({status}) for {model}: {short}")
}

#[cfg(test)]
mod msg_tests {
    use super::*;

    #[test]
    fn errors_say_what_to_do() {
        assert!(unreachable_msg("ollama", "http://127.0.0.1:11434", "connection refused").contains("ollama serve"));
        assert!(http_msg("ollama", "ollama", 404, r#"{"error":"model 'qwen3:8b' not found, try pulling it first"}"#, "qwen3:8b").contains("ollama pull qwen3:8b"));
        assert!(http_msg("ollama", "ollama", 500, "CUDA error: out of memory", "big:70b").contains("didn't fit"));
        assert!(http_msg("openai", "vllm", 400, "This model's maximum context length is 8192 tokens. However, you requested 9000 tokens; prompt too long, exceeds", "m").contains("context"));
    }
}

/// How long Ollama keeps a model loaded: forever for a model Ocadox keeps
/// loaded (Ocadox unloads it itself when needed), 30 minutes for the rest.
fn keep_alive(model: &ModelSpec) -> Value {
    if model.resident {
        json!(-1)
    } else {
        json!("30m")
    }
}
