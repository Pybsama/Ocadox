//! Reading the web: agents and workers can search and read public pages and
//! docs. Only the page is fetched; everything that reads it is one of your
//! local models. Offline mode turns it off.
//!
//! The brain does the reading: with a question, a long page is cut into
//! pieces and the model routed for quick work (usually one that's already
//! loaded) pulls out what answers it, so a 32K-context model never has to
//! swallow a whole site. Each answer is recorded like any other result.

use crate::engine::Engine;
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebSpec {
    /// Let agents read and search the web (offline mode overrides it).
    pub enabled: bool,
    /// Where searches go: a DuckDuckGo-style HTML results page (q= is added).
    pub search_url: String,
}

impl Default for WebSpec {
    fn default() -> Self {
        Self { enabled: true, search_url: "https://html.duckduckgo.com/html/".into() }
    }
}

const MAX_BYTES: usize = 3_000_000;
const PIECE: usize = 12_000;
const MAX_PIECES: usize = 8;

pub fn available(engine: &Engine) -> bool {
    engine.cfg.read().unwrap().web.enabled && !engine.offline.load(std::sync::atomic::Ordering::SeqCst)
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().timeout(Duration::from_secs(25)).user_agent("Mozilla/5.0 (compatible; Ocadox; local agent)").build()?)
}

async fn fetch(engine: &Engine, url: &str) -> Result<(String, String)> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("Give a web address starting with http:// or https://.");
    }
    if engine.offline.load(std::sync::atomic::Ordering::SeqCst) {
        bail!("Offline mode is on, so Ocadox won't read the web. Turn it off in Limits to use this.");
    }
    if !engine.cfg.read().unwrap().web.enabled {
        bail!("Reading the web is turned off (\"web\": {{\"enabled\": false}}).");
    }
    crate::net::check(engine.offline.load(std::sync::atomic::Ordering::SeqCst), url, "web reading")?;
    let r = client()?.get(url).send().await.map_err(|e| anyhow!("Couldn't reach {url}: {e}"))?;
    if !r.status().is_success() {
        bail!("{url} answered {}.", r.status());
    }
    let ctype = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
    if !(ctype.is_empty() || ctype.contains("html") || ctype.contains("text") || ctype.contains("json") || ctype.contains("xml")) {
        bail!("{url} is {ctype}, not a page Ocadox can read.");
    }
    let bytes = r.bytes().await?;
    let body = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_BYTES)]).to_string();
    Ok((body, ctype))
}

/// Remove a whole element, tags and contents (script, style...).
fn drop_blocks(html: &str, tag: &str) -> String {
    let lower = html.to_lowercase();
    let (open, close) = (format!("<{tag}"), format!("</{tag}>"));
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    while let Some(s) = lower[i..].find(&open).map(|p| p + i) {
        out.push_str(&html[i..s]);
        match lower[s..].find(&close) {
            Some(e) => i = s + e + close.len(),
            None => {
                i = html.len();
                break;
            }
        }
    }
    out.push_str(&html[i.min(html.len())..]);
    out
}

fn entities(s: &str) -> String {
    s.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&#x27;", "'").replace("&apos;", "'").replace("&mdash;", "—").replace("&ndash;", "–").replace("&hellip;", "…").replace("&amp;", "&")
}

/// The readable text of a page: (title, text).
pub fn to_text(html: &str) -> (String, String) {
    let lower = html.to_lowercase();
    let title = lower.find("<title").and_then(|s| lower[s..].find('>').map(|g| s + g + 1)).and_then(|s| lower[s..].find("</title>").map(|e| entities(html[s..s + e].trim()))).unwrap_or_default();
    let mut h = html.to_string();
    for t in ["script", "style", "noscript", "svg", "head", "nav", "footer", "form", "iframe"] {
        h = drop_blocks(&h, t);
    }
    let mut out = String::with_capacity(h.len() / 2);
    let mut in_tag = false;
    let mut tag = String::new();
    for c in h.chars() {
        match c {
            '<' => {
                in_tag = true;
                tag.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
                if ["p", "br", "div", "li", "tr", "h1", "h2", "h3", "h4", "h5", "h6", "pre", "section", "article", "table", "ul", "ol", "dt", "dd", "blockquote"].contains(&name.as_str()) {
                    out.push('\n');
                    if name == "li" && !tag.starts_with('/') {
                        out.push_str("- ");
                    }
                } else if name == "td" || name == "th" {
                    out.push_str(" | ");
                }
            }
            _ if in_tag => tag.push(c),
            _ => out.push(c),
        }
    }
    let text = entities(&out);
    let mut lines: Vec<String> = vec![];
    for l in text.lines() {
        let l = l.split_whitespace().collect::<Vec<_>>().join(" ");
        if l.is_empty() || l == "-" {
            if lines.last().is_some_and(|x| !x.is_empty()) {
                lines.push(String::new());
            }
            continue;
        }
        lines.push(l);
    }
    (title, lines.join("\n").trim().to_string())
}

/// Ask a local model, routed by the brain for `skill`, with the caller's
/// model let go if it's a different one and taken back after.
pub async fn brain_ask(engine: &Engine, run_id: &str, caller: Option<&str>, skill: &str, system: &str, user: &str) -> Result<(String, String)> {
    let route = engine.router.route(skill)?;
    let model = engine.model(&route.model)?;
    engine.bus.emit(json!({"type": "route", "runId": run_id, "stepId": format!("{skill}-read"), "kind": "read", "model": route.model, "reason": route.reason}));
    let same = caller == Some(route.model.as_str());
    if let (Some(c), false) = (caller, same) {
        engine.scheduler.release(c);
    }
    let r = async {
        if !same {
            engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await?;
        }
        let r = engine.chat(&model, &[json!({"role": "system", "content": system}), json!({"role": "user", "content": user})], crate::backends::ChatOpts { temperature: Some(0.1), max_tokens: Some(700), ..Default::default() }).await;
        if !same {
            engine.scheduler.release(&route.model);
        }
        r
    }
    .await;
    if let (Some(c), false) = (caller, same) {
        let _ = engine.scheduler.acquire(c, None).await;
    }
    let text = r?.text.trim().to_string();
    engine.history.record(&route.model, skill, !text.is_empty());
    Ok((text, route.model))
}

/// Read a page. Without a question: its text (cut to a sensible length).
/// With one: what in the page answers it, pulled out piece by piece.
pub async fn read(engine: &Engine, run_id: &str, caller: Option<&str>, url: &str, question: &str) -> Result<(String, String)> {
    let (body, ctype) = fetch(engine, url).await?;
    let (title, text) = if ctype.contains("html") || body.trim_start().starts_with('<') { to_text(&body) } else { (String::new(), body) };
    if text.trim().is_empty() {
        bail!("{url} has no text Ocadox can read (it may need JavaScript).");
    }
    let head = if title.is_empty() { url.to_string() } else { format!("{title} ({url})") };
    if question.trim().is_empty() {
        let cut: String = text.chars().take(PIECE).collect();
        let more = if cut.len() < text.len() { format!("\n\n[The page goes on: {} more characters. Ask with a question to have the rest read for you.]", text.len() - cut.len()) } else { String::new() };
        return Ok((format!("{head}\n\n{cut}{more}"), text));
    }
    let chars: Vec<char> = text.chars().collect();
    let pieces: Vec<String> = chars.chunks(PIECE).take(MAX_PIECES).map(|c| c.iter().collect()).collect();
    let mut found = vec![];
    for (i, p) in pieces.iter().enumerate() {
        let (ans, _) = brain_ask(
            engine,
            run_id,
            caller,
            "fast",
            "[[ocadox:read]] You read part of a web page for a teammate. Pull out exactly what answers their question: facts, code, commands, version numbers, quoted precisely. If this part has nothing on it, reply NONE.",
            &format!("Question: {question}\n\nPage: {head}, part {} of {}\n\nPage text:\n{p}", i + 1, pieces.len()),
        )
        .await?;
        if !ans.is_empty() && !ans.trim().eq_ignore_ascii_case("none") {
            found.push(ans);
        }
    }
    let skipped = if chars.len() > PIECE * MAX_PIECES { "\n\n(Only the first part of this long page was read.)" } else { "" };
    let answer = if found.is_empty() { format!("{head}\n\nNothing on this page answers that.{skipped}") } else { format!("{head}\n\n{}{skipped}", found.join("\n\n")) };
    Ok((answer, text))
}

/// Search the web: titles, addresses and snippets.
pub async fn search(engine: &Engine, query: &str) -> Result<String> {
    if query.trim().is_empty() {
        bail!("Say what to search for.");
    }
    let base = engine.cfg.read().unwrap().web.search_url.clone();
    let mut url = reqwest::Url::parse(&base).map_err(|_| anyhow!("web.search_url isn't a web address."))?;
    url.query_pairs_mut().append_pair("q", query.trim());
    let (body, _) = fetch(engine, url.as_str()).await?;
    let results = parse_results(&body);
    if results.is_empty() {
        return Ok(format!("No results for \"{}\".", query.trim()));
    }
    Ok(results.iter().take(8).enumerate().map(|(i, (t, u, s))| format!("{}. {t}\n   {u}\n   {s}", i + 1)).collect::<Vec<_>>().join("\n"))
}

/// (title, address, snippet) from a DuckDuckGo HTML results page.
pub fn parse_results(html: &str) -> Vec<(String, String, String)> {
    let mut out = vec![];
    for part in html.split("class=\"result__a\"").skip(1) {
        let href = part.split("href=\"").nth(1).and_then(|r| r.split('"').next()).unwrap_or("");
        let title = part.split_once('>').and_then(|(_, r)| r.split("</a>").next()).map(|t| to_text(t).1).unwrap_or_default();
        // DuckDuckGo wraps the address: //duckduckgo.com/l/?uddg=<encoded>
        let addr = if let Some(enc) = href.split("uddg=").nth(1) {
            let enc = enc.split('&').next().unwrap_or("");
            reqwest::Url::parse(&format!("http://x/?u={enc}")).ok().and_then(|u| u.query_pairs().find(|(k, _)| k == "u").map(|(_, v)| v.to_string())).unwrap_or_default()
        } else {
            entities(href)
        };
        let snippet = part.split("class=\"result__snippet\"").nth(1).and_then(|r| r.split_once('>')).and_then(|(_, r)| r.split("</a>").next()).map(|t| to_text(t).1).unwrap_or_default();
        if !addr.is_empty() && !title.is_empty() {
            out.push((title, addr, snippet));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_to_text() {
        let (t, x) = to_text("<html><head><title>Docs &amp; more</title><style>p{}</style></head><body><nav>menu</nav><h1>Install</h1><p>Run <code>cargo add serde</code>.</p><script>alert(1)</script><ul><li>One</li><li>Two</li></ul></body></html>");
        assert_eq!(t, "Docs & more");
        assert!(x.contains("Install") && x.contains("Run cargo add serde.") && x.contains("- One") && x.contains("- Two"), "{x}");
        assert!(!x.contains("alert") && !x.contains("menu") && !x.contains("p{}"), "{x}");
    }

    #[test]
    fn search_results() {
        let html = r#"<a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdocs.rs%2Fserde&amp;rut=x">serde - <b>Rust</b></a><a class="result__snippet" href="x">A <b>serialization</b> framework</a>"#;
        let r = parse_results(html);
        assert_eq!(r, vec![("serde - Rust".to_string(), "https://docs.rs/serde".to_string(), "A serialization framework".to_string())]);
    }
}
