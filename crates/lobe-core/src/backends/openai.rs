//! OpenAI-compatible servers: llama.cpp's llama-server, Ollama, vLLM,
//! LM Studio, or llama-swap in front of several llama-servers.
//!
//!   ollama     – load/unload with keep_alive on /api/generate
//!   llama-swap – models load on first request; GET /unload frees them
//!   llamacpp   – one model per server; LoRA adapters via POST /lora-adapters
//!   openai     – anything else; load/unload are no-ops

use super::{ChatOpts, ChatResult};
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
        crate::net::check(self.offline.load(std::sync::atomic::Ordering::SeqCst), &self.spec.url, "model server")?;
        if self.spec.kind == "ollama" {
            return self.chat_ollama(model, messages, opts).await;
        }
        let mut body = json!({
            "model": model.model,
            "messages": messages,
            "stream": true,
            "temperature": opts.temperature.unwrap_or(0.2),
        });
        if let Some(n) = opts.max_tokens {
            body["max_tokens"] = json!(n);
        }
        if opts.logprobs {
            body["logprobs"] = json!(true);
        }
        if let (Some(schema), true) = (&opts.schema, model.constrained) {
            body["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "reply", "strict": true, "schema": schema}});
        }

        let start = Instant::now();
        let resp = self
            .req(reqwest::Method::POST, "/v1/chat/completions")
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow!("{}: {e}", self.spec.id))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("{} returned {status}: {}", self.spec.id, text.chars().take(400).collect::<String>());
        }

        let mut stream = resp.bytes_stream();
        let mut buf = String::new();
        let mut text = String::new();
        let mut tokens = 0u64;
        let mut logprobs: Vec<(String, f64)> = vec![];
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
        Ok(ChatResult { text, tokens, seconds: start.elapsed().as_secs_f64(), logprobs })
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
        let mut body = json!({"model": model.model, "messages": msgs, "stream": true, "options": options, "keep_alive": "30m"});
        if let (Some(schema), true) = (&opts.schema, model.constrained) {
            body["format"] = schema.clone();
        }
        if opts.logprobs {
            body["logprobs"] = json!(true);
        }
        let start = Instant::now();
        let resp = self.req(reqwest::Method::POST, "/api/chat").json(&body).send().await.map_err(|e| anyhow!("{}: {e}", self.spec.id))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("{} returned {status}: {}", self.spec.id, text.chars().take(400).collect::<String>());
        }
        let mut stream = resp.bytes_stream();
        let mut buf = String::new();
        let mut text = String::new();
        let mut tokens = 0u64;
        let mut logprobs: Vec<(String, f64)> = vec![];
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| anyhow!("{}: {e}", self.spec.id))?;
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(nl) = buf.find('\n') {
                let line = buf[..nl].trim().to_string();
                buf.drain(..=nl);
                let Ok(j) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(e) = j["error"].as_str() {
                    bail!("{}: {e}", self.spec.id);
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
        Ok(ChatResult { text, tokens, seconds: start.elapsed().as_secs_f64(), logprobs })
    }

    pub async fn list_models(&self) -> Result<Vec<String>> {
        crate::net::check(self.offline.load(std::sync::atomic::Ordering::SeqCst), &self.spec.url, "model server")?;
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
        crate::net::check(self.offline.load(std::sync::atomic::Ordering::SeqCst), &self.spec.url, "model server")?;
        match self.spec.kind.as_str() {
            "ollama" => {
                self.post("/api/generate", json!({"model": model.model, "keep_alive": "30m", "options": {"num_ctx": model.ctx}})).await?;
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
        crate::net::check(self.offline.load(std::sync::atomic::Ordering::SeqCst), &self.spec.url, "model server")?;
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
        crate::net::check(self.offline.load(std::sync::atomic::Ordering::SeqCst), &self.spec.url, "model server")?;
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
        crate::net::check(self.offline.load(std::sync::atomic::Ordering::SeqCst), &self.spec.url, "model server")?;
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
        crate::net::check(self.offline.load(std::sync::atomic::Ordering::SeqCst), &self.spec.url, "model server")?;
        let (path, body) = match self.spec.kind.as_str() {
            "ollama" => (
                "/api/generate".to_string(),
                json!({"model": model.model, "prompt": prefix, "suffix": suffix, "stream": false, "keep_alive": "30m",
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
        crate::net::check(self.offline.load(std::sync::atomic::Ordering::SeqCst), &self.spec.url, "model server")?;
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
fn to_ollama_message(m: &Value) -> Value {
    let role = m["role"].clone();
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
