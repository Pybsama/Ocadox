//! "Where is the code that does X?" without knowing its name.
//!
//! The project is cut into chunks (one per definition where the parser found
//! them, otherwise windows of lines). Chunks are ranked with BM25 on words
//! split from identifiers (`parseUserId` → parse, user, id), so it works with
//! no extra model. If you set `search.embed_model` to a local embedding model
//! (for example `nomic-embed-text` on Ollama), Ocadox also embeds the chunks and
//! blends similarity in. Embeddings are cached by chunk hash in
//! `.ocadox/index/embeddings.json`, so only changed code is embedded again.

use crate::engine::Engine;
use crate::symbols::{fnv, index};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const WINDOW: usize = 40;
const MAX_CHUNK_CHARS: usize = 1800;

#[derive(Debug, Clone)]
pub struct Chunk {
    pub path: String,
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// Split an identifier-rich text into lowercase words.
pub fn terms(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut prev_lower = false;
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if cur.len() >= 2 {
            out.push(cur.to_lowercase());
        }
        cur.clear();
    };
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            if ch.is_uppercase() && prev_lower {
                flush(&mut cur, &mut out);
            }
            prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
            cur.push(ch);
        } else {
            flush(&mut cur, &mut out);
            prev_lower = false;
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// Cut the project into chunks.
pub fn chunks(root: &str, cache_dir: Option<&Path>) -> Vec<Chunk> {
    let idx = index(root, cache_dir);
    let mut out = vec![];
    for f in &idx.files {
        if f.hash == 0 {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(Path::new(root).join(&f.path)) else { continue };
        let lines: Vec<&str> = src.lines().collect();
        if lines.is_empty() {
            continue;
        }
        let mut starts: Vec<usize> = f.defs.iter().map(|d| d.line.max(1)).collect();
        starts.dedup();
        if starts.is_empty() || starts[0] > 1 {
            starts.insert(0, 1);
        }
        let mut bounds = vec![];
        for (i, s) in starts.iter().enumerate() {
            let e = starts.get(i + 1).map(|n| n - 1).unwrap_or(lines.len());
            // Long spans get cut into windows.
            let mut a = *s;
            while a <= e {
                let b = (a + WINDOW - 1).min(e);
                bounds.push((a, b));
                a = b + 1;
            }
        }
        for (a, b) in bounds {
            let mut text = format!("{}\n", f.path);
            text.push_str(&lines[a - 1..b.min(lines.len())].join("\n"));
            if text.trim().lines().count() <= 1 {
                continue;
            }
            if text.len() > MAX_CHUNK_CHARS {
                let mut cut = MAX_CHUNK_CHARS;
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
            }
            out.push(Chunk { path: f.path.clone(), start: a, end: b, text });
        }
    }
    out
}

/// BM25 scores for every chunk.
pub fn bm25(chunks: &[Chunk], query: &str) -> Vec<f64> {
    let q: Vec<String> = {
        let mut t = terms(query);
        t.sort();
        t.dedup();
        t
    };
    if q.is_empty() || chunks.is_empty() {
        return vec![0.0; chunks.len()];
    }
    let docs: Vec<HashMap<String, f64>> = chunks
        .iter()
        .map(|c| {
            let mut m = HashMap::new();
            for t in terms(&c.text) {
                *m.entry(t).or_insert(0.0) += 1.0;
            }
            m
        })
        .collect();
    let lens: Vec<f64> = docs.iter().map(|d| d.values().sum()).collect();
    let avg = lens.iter().sum::<f64>() / lens.len() as f64;
    let n = docs.len() as f64;
    let (k1, b) = (1.2, 0.75);
    let idf: HashMap<&str, f64> = q
        .iter()
        .map(|t| {
            let df = docs.iter().filter(|d| d.contains_key(t)).count() as f64;
            (t.as_str(), ((n - df + 0.5) / (df + 0.5) + 1.0).ln())
        })
        .collect();
    docs.iter()
        .zip(&lens)
        .map(|(d, len)| {
            q.iter()
                .map(|t| {
                    let tf = d.get(t).copied().unwrap_or(0.0);
                    if tf == 0.0 {
                        return 0.0;
                    }
                    idf[t.as_str()] * tf * (k1 + 1.0) / (tf + k1 * (1.0 - b + b * len / avg.max(1.0)))
                })
                .sum()
        })
        .collect()
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let (mut d, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        d += (*x as f64) * (*y as f64);
        na += (*x as f64).powi(2);
        nb += (*y as f64).powi(2);
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        d / (na.sqrt() * nb.sqrt())
    }
}

fn emb_cache_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join("embeddings.json")
}

/// Embedding similarities, or None when no embedding model is set up.
async fn similarities(engine: &Engine, chunks: &[Chunk], query: &str, cache_dir: &Path) -> Option<Vec<f64>> {
    let spec = engine.cfg.read().unwrap().search.clone();
    let model = spec.embed_model.clone()?;
    let backend = engine.scheduler.embed_backend(spec.embed_backend.as_deref())?;
    let path = emb_cache_path(cache_dir);
    let mut cache: HashMap<String, Vec<f32>> = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let keys: Vec<String> = chunks.iter().map(|c| format!("{:x}", fnv(c.text.as_bytes()))).collect();
    let missing: Vec<usize> = (0..chunks.len()).filter(|i| !cache.contains_key(&keys[*i])).take(spec.max_chunks).collect();
    for batch in missing.chunks(32) {
        let texts: Vec<String> = batch.iter().map(|i| chunks[*i].text.clone()).collect();
        match backend.embed(&model, &texts).await {
            Ok(vs) if vs.len() == texts.len() => {
                for (i, v) in batch.iter().zip(vs) {
                    cache.insert(keys[*i].clone(), v);
                }
            }
            _ => return None,
        }
    }
    // Keep the cache to chunks that still exist.
    let live: std::collections::HashSet<&String> = keys.iter().collect();
    cache.retain(|k, _| live.contains(k));
    let _ = std::fs::create_dir_all(cache_dir);
    let _ = std::fs::write(&path, serde_json::to_string(&cache).unwrap_or_default());
    let q = backend.embed(&model, &[query.to_string()]).await.ok()?.into_iter().next()?;
    Some(keys.iter().map(|k| cache.get(k).map(|v| cosine(v, &q)).unwrap_or(0.0)).collect())
}

/// Search, returning the best chunks with their scores.
pub async fn find(engine: &Engine, root: &str, query: &str, limit: usize) -> Vec<(Chunk, f64)> {
    let cache_dir = engine.cfg.read().unwrap().state_dir().join("index");
    let (root_s, dir) = (root.to_string(), cache_dir.clone());
    let all = tokio::task::spawn_blocking(move || chunks(&root_s, Some(&dir))).await.unwrap_or_default();
    if all.is_empty() {
        return vec![];
    }
    let kw = bm25(&all, query);
    let max_kw = kw.iter().cloned().fold(0.0, f64::max);
    let kw: Vec<f64> = kw.iter().map(|s| if max_kw > 0.0 { s / max_kw } else { 0.0 }).collect();
    let scores: Vec<f64> = match similarities(engine, &all, query, &cache_dir).await {
        Some(sim) => kw.iter().zip(&sim).map(|(k, s)| 0.45 * k + 0.55 * s.max(0.0)).collect(),
        None => kw,
    };
    let mut order: Vec<usize> = (0..all.len()).filter(|i| scores[*i] > 0.0).collect();
    order.sort_by(|a, b| scores[*b].partial_cmp(&scores[*a]).unwrap_or(std::cmp::Ordering::Equal));
    order.into_iter().take(limit).map(|i| (all[i].clone(), scores[i])).collect()
}

/// The text a model gets back from `find_code`.
pub async fn find_text(engine: &Engine, root: &str, query: &str) -> String {
    if query.trim().is_empty() {
        return "Describe what the code does, e.g. \"where passwords are checked\".".into();
    }
    let hits = find(engine, root, query, 8).await;
    if hits.is_empty() {
        return format!("Nothing matched \"{query}\". Try other words, or search for an exact name.");
    }
    let mut out = String::new();
    for (c, s) in hits {
        let body: String = c.text.lines().skip(1).take(8).collect::<Vec<_>>().join("\n");
        out.push_str(&format!("{}:{}-{} (match {:.2})\n{}\n\n", c.path, c.start, c.end, s, body));
    }
    out
}

/// Summary of the index for the app.
pub fn status(engine: &Engine) -> Value {
    let cfg = engine.cfg.read().unwrap().clone();
    let cache = cfg.state_dir().join("index");
    let idx = index(&cfg.workspace, Some(&cache));
    let mut by_parser: HashMap<String, usize> = HashMap::new();
    for f in &idx.files {
        *by_parser.entry(f.parser.clone()).or_insert(0) += 1;
    }
    json!({
        "files": idx.files.len(),
        "symbols": idx.files.iter().map(|f| f.defs.len()).sum::<usize>(),
        "by_parser": by_parser,
        "languages": crate::symbols::parsed_languages(),
        "embed_model": cfg.search.embed_model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_words() {
        assert_eq!(terms("parseUserID from get_user_name"), ["parse", "user", "id", "from", "get", "user", "name"]);
    }

    #[test]
    fn bm25_prefers_the_right_chunk() {
        let mk = |p: &str, t: &str| Chunk { path: p.into(), start: 1, end: 3, text: format!("{p}\n{t}") };
        let cs = vec![mk("a.rs", "fn render_page() { draw_html() }"), mk("b.rs", "fn check_password(user, pw) { hash(pw) == user.password_hash }"), mk("c.rs", "fn main() {}")];
        let s = bm25(&cs, "where is the password checked");
        assert!(s[1] > s[0] && s[1] > s[2], "{s:?}");
    }
}
