//! Each model's real layout (layers that keep a KV cache, KV heads, head
//! size), read from Ollama, so memory estimates are exact instead of a rule of
//! thumb. The rule of thumb is cautious: it can say a model doesn't fit at 32K
//! when it does.

use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Arch {
    /// Layers that keep a KV cache (hybrid models skip it on most layers).
    pub layers: u64,
    pub kv_heads: u64,
    pub head_dim: u64,
}

/// The layout from Ollama's `model_info`. None when the model stores its cache
/// in a way this can't size exactly (compressed MLA caches, sliding windows):
/// those keep the cautious estimate.
pub fn from_model_info(info: &Map<String, Value>) -> Option<Arch> {
    let arch = info.get("general.architecture")?.as_str()?;
    let key = |k: &str| info.get(&format!("{arch}.{k}"));
    if key("attention.kv_lora_rank").is_some() || key("attention.sliding_window").is_some() {
        return None;
    }
    let blocks = key("block_count")?.as_u64()?;
    let (mut layers, kv_heads) = match key("attention.head_count_kv")? {
        Value::Number(n) => (blocks, n.as_u64()?),
        // Per layer; 0 marks a layer without attention (a hybrid model).
        Value::Array(a) => {
            let per: Vec<u64> = a.iter().filter_map(Value::as_u64).collect();
            (per.iter().filter(|&&h| h > 0).count() as u64, per.iter().copied().max()?)
        }
        _ => return None,
    };
    // Hybrid models that only use full attention every Nth layer.
    if let Some(n) = info.iter().find(|(k, _)| k.starts_with(arch) && k.ends_with("full_attention_interval")).and_then(|(_, v)| v.as_u64()).filter(|n| *n > 1) {
        layers = blocks.div_ceil(n);
    }
    let head_dim = match (key("attention.key_length").and_then(Value::as_u64), key("attention.value_length").and_then(Value::as_u64)) {
        (Some(k), Some(v)) => (k + v).div_ceil(2),
        (Some(k), None) => k,
        _ => key("embedding_length")?.as_u64()? / key("attention.head_count")?.as_u64()?.max(1),
    };
    (layers > 0 && kv_heads > 0 && head_dim > 0).then_some(Arch { layers, kv_heads, head_dim })
}

/// What Ollama says about a model.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Show {
    pub arch: Option<Arch>,
    /// Whether Ollama lists "tools" among its capabilities (None: it didn't say).
    pub tools: Option<bool>,
}

pub fn from_show(j: &Value) -> Show {
    Show {
        arch: j["model_info"].as_object().and_then(from_model_info),
        tools: j["capabilities"].as_array().map(|c| c.iter().any(|x| x == "tools")),
    }
}

fn known() -> &'static Mutex<HashMap<String, Show>> {
    static K: OnceLock<Mutex<HashMap<String, Show>>> = OnceLock::new();
    K.get_or_init(Default::default)
}

/// Ask Ollama about `model`: once per model per session, then from memory.
pub async fn ollama(url: &str, model: &str) -> Option<Show> {
    let key = format!("{url} {model}");
    if let Some(s) = known().lock().unwrap().get(&key) {
        return Some(*s);
    }
    let http = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().ok()?;
    let j: Value = http.post(format!("{}/api/show", url.trim_end_matches('/'))).json(&serde_json::json!({"model": model})).send().await.ok()?.json().await.ok()?;
    let s = from_show(&j);
    known().lock().unwrap().insert(key, s);
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn info(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn reads_a_plain_layout() {
        // Qwen3-Coder 30B-A3B.
        let i = info(json!({"general.architecture": "qwen3moe", "qwen3moe.block_count": 48, "qwen3moe.attention.head_count_kv": 4, "qwen3moe.attention.key_length": 128, "qwen3moe.attention.value_length": 128}));
        assert_eq!(from_model_info(&i), Some(Arch { layers: 48, kv_heads: 4, head_dim: 128 }));
    }

    #[test]
    fn hybrid_models_only_count_their_attention_layers() {
        let i = info(json!({"general.architecture": "h", "h.block_count": 8, "h.attention.head_count_kv": [0, 0, 0, 4, 0, 0, 0, 4], "h.attention.key_length": 256}));
        assert_eq!(from_model_info(&i), Some(Arch { layers: 2, kv_heads: 4, head_dim: 256 }));
        let i = info(json!({"general.architecture": "n", "n.block_count": 48, "n.full_attention_interval": 4, "n.attention.head_count_kv": 2, "n.attention.key_length": 256}));
        assert_eq!(from_model_info(&i).unwrap().layers, 12);
    }

    #[test]
    fn reads_tool_support() {
        assert_eq!(from_show(&json!({"capabilities": ["completion", "tools"]})).tools, Some(true));
        assert_eq!(from_show(&json!({"capabilities": ["completion", "thinking"]})).tools, Some(false));
        assert_eq!(from_show(&json!({})).tools, None);
    }

    #[test]
    fn layouts_it_cant_size_keep_the_cautious_estimate() {
        let i = info(json!({"general.architecture": "d", "d.block_count": 47, "d.attention.head_count_kv": 1, "d.attention.kv_lora_rank": 512}));
        assert_eq!(from_model_info(&i), None);
        let i = info(json!({"general.architecture": "g", "g.block_count": 30, "g.attention.head_count_kv": 8, "g.attention.sliding_window": 1024, "g.attention.key_length": 128}));
        assert_eq!(from_model_info(&i), None);
    }
}
