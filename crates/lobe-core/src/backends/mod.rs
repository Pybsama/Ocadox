//! Model backends. Anything OpenAI-compatible works; the backend "kind" only
//! changes how loading and unloading are done.

mod mock;
mod openai;

pub use mock::{MockBackend, MOCK_VRAM};
pub use openai::OpenAiBackend;

use crate::config::{BackendSpec, ModelSpec};
use anyhow::Result;
use serde_json::Value;
use std::sync::Arc;

pub type TokenFn = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Default)]
pub struct ChatOpts {
    /// JSON schema to constrain the reply (used only if the model is marked `constrained`).
    pub schema: Option<Value>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
    pub on_token: Option<TokenFn>,
    /// Ask for per-token log probabilities (for doubt highlighting).
    pub logprobs: bool,
    /// Native tool definitions (OpenAI format). When set, the model may answer
    /// with tool calls instead of text.
    pub tools: Option<Value>,
}

/// One native tool call from a model.
#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Debug, Clone)]
pub struct ChatResult {
    pub text: String,
    pub tokens: u64,
    pub seconds: f64,
    /// (token text, log probability) when requested and supported.
    pub logprobs: Vec<(String, f64)>,
    /// Native tool calls, when tools were offered and the model used them.
    pub tool_calls: Vec<ToolCall>,
}

pub enum Backend {
    OpenAi(OpenAiBackend),
    Mock(MockBackend),
}

impl Backend {
    pub fn new(spec: &BackendSpec, offline: crate::net::Switch) -> Self {
        if spec.kind == "mock" {
            Backend::Mock(MockBackend)
        } else {
            Backend::OpenAi(OpenAiBackend::new(spec.clone(), offline))
        }
    }

    /// Send a chat request and stream the reply. `messages` are OpenAI-style
    /// objects; content may be a string or a list of text and image parts.
    pub async fn chat(&self, model: &ModelSpec, messages: &[Value], opts: ChatOpts) -> Result<ChatResult> {
        match self {
            Backend::OpenAi(b) => b.chat(model, messages, opts).await,
            Backend::Mock(b) => b.chat(model, messages, opts).await,
        }
    }

    pub async fn load(&self, model: &ModelSpec) -> Result<()> {
        match self {
            Backend::OpenAi(b) => b.load(model).await,
            Backend::Mock(b) => b.load(model).await,
        }
    }

    pub async fn unload(&self, model: &ModelSpec) -> Result<()> {
        match self {
            Backend::OpenAi(b) => b.unload(model).await,
            Backend::Mock(b) => b.unload(model).await,
        }
    }

    /// Model names the backend can serve right now. The demo backend serves anything ("*").
    pub async fn list_models(&self) -> Result<Vec<String>> {
        match self {
            Backend::OpenAi(b) => b.list_models().await,
            Backend::Mock(_) => Ok(vec!["*".into()]),
        }
    }

    /// Save or restore llama-server's prompt cache for slot 0 (`action` is
    /// "save" or "restore"). Needs llama-server started with --slot-save-path.
    pub async fn slot(&self, model: &ModelSpec, action: &str, filename: &str) -> Result<()> {
        match self {
            Backend::OpenAi(b) => b.slot(model, action, filename).await,
            Backend::Mock(_) => {
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                Ok(())
            }
        }
    }

    /// Fill in the middle: the code that goes between `prefix` and `suffix`.
    pub async fn complete(&self, model: &ModelSpec, prefix: &str, suffix: &str, max_tokens: u32) -> Result<String> {
        match self {
            Backend::OpenAi(b) => b.complete(model, prefix, suffix, max_tokens).await,
            Backend::Mock(_) => Ok(mock::complete(prefix)),
        }
    }

    /// Embedding vectors for `texts` from an embedding model.
    pub async fn embed(&self, model: &str, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        match self {
            Backend::OpenAi(b) => b.embed(model, texts).await,
            Backend::Mock(_) => Ok(texts.iter().map(|t| mock::embed(t)).collect()),
        }
    }

    /// Switch LoRA adapters: adapter index -> scale.
    pub async fn set_adapters(&self, model: &ModelSpec, scales: &[(u32, f64)]) -> Result<()> {
        match self {
            Backend::OpenAi(b) => b.set_adapters(model, scales).await,
            Backend::Mock(_) => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                Ok(())
            }
        }
    }
}
