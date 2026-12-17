//! Ready-made connections: MCP servers for apps you use, set up in a click.
//! Each runs on your computer and talks to the app directly; your models
//! stay local and only the app's own data goes back and forth.
//!
//! The brain keeps them small for local models: a connection's tools are
//! offered only when the task is about it (its words, or "#github"), and a
//! connection with many tools offers only the ones that fit the task best,
//! so a 32K-context model isn't handed ninety tool descriptions.

use crate::config::McpServerSpec;
use crate::engine::Engine;
use anyhow::{bail, Result};
use serde_json::{json, Value};

pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub what: &'static str,
    /// What it needs on your computer: "docker", "npx" or "uv".
    pub needs: &'static str,
    /// Secrets to ask for: (env var, label, where to get it).
    pub secrets: &'static [(&'static str, &'static str, &'static str)],
    /// Words that make a task about it.
    pub when: &'static [&'static str],
    pub max_tools: usize,
    pub note: &'static str,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "github",
        name: "GitHub",
        what: "Issues, pull requests, repos, releases and Actions runs, from GitHub's own MCP server.",
        needs: "docker",
        secrets: &[("GITHUB_PERSONAL_ACCESS_TOKEN", "Personal access token", "github.com/settings/tokens (fine-grained, with access to the repos you want)")],
        when: &["github", "issue", "issues", "pull request", "pr", "prs", "release", "releases", "actions", "workflow", "ci", "repo", "repos", "repository", "star", "fork", "#github"],
        max_tools: 18,
        note: "Runs GitHub's server in Docker (ghcr.io/github/github-mcp-server), or the github-mcp-server program if it's on your PATH.",
    },
    Preset {
        id: "browser",
        name: "Browser (Playwright)",
        what: "A real browser agents can click, type and scroll in: play-test your web games, check your sites, fill forms.",
        needs: "npx",
        secrets: &[],
        when: &["browser", "click", "website", "site", "web page", "webpage", "play-test", "playtest", "play test", "form", "login", "log in", "screenshot", "#browser"],
        max_tools: 16,
        note: "Microsoft's Playwright MCP server, headless. Needs Node.js.",
    },
    Preset {
        id: "blender",
        name: "Blender",
        what: "Make and change 3D scenes, models and materials in Blender: game assets, props, renders.",
        needs: "uv",
        secrets: &[],
        when: &["blender", "3d", "mesh", "model", "models", "material", "render", "scene", "asset", "assets", "prop", "props", "#blender"],
        max_tools: 14,
        note: "Community server (mcp-for-blender, GPL). In Blender: install its add-on (uvx mcp-for-blender install-addon), enable it, and click Start MCP Server in the MCP for Blender tab.",
    },
    Preset {
        id: "folders",
        name: "Other folders",
        what: "Read and write files in folders outside the project, like your art, music or asset folders.",
        needs: "npx",
        secrets: &[("FOLDERS", "Folders (separate with ;)", "for example D:\\Art;D:\\Music")],
        when: &[],
        max_tools: 0,
        note: "The MCP project's filesystem server, limited to the folders you list. Needs Node.js.",
    },
    Preset {
        id: "notion",
        name: "Notion",
        what: "Search, read and write your Notion pages and databases.",
        needs: "npx",
        secrets: &[("NOTION_TOKEN", "Integration token", "notion.so/profile/integrations (then share pages with the integration)")],
        when: &["notion", "page", "pages", "database", "notes", "wiki", "doc", "docs", "#notion"],
        max_tools: 14,
        note: "Notion's local server still works but Notion no longer maintains it; it points people to its hosted one, which Ocadox doesn't use.",
    },
];

/// Tokens are kept out of ocadox.config.json (which can end up in a repo), in
/// ~/.ocadox/secrets.json; the config only says "secret:NAME".
pub fn secrets_file() -> std::path::PathBuf {
    if let Some(f) = std::env::var_os("OCADOX_SECRETS_FILE") {
        return f.into();
    }
    let h = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    h.join(".ocadox").join("secrets.json")
}

pub(crate) fn save_secret(key: &str, value: &str) -> Result<()> {
    let f = secrets_file();
    let mut all: serde_json::Map<String, Value> = std::fs::read_to_string(&f).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    all.insert(key.into(), json!(value));
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&f, serde_json::to_string_pretty(&all)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// An env value from the config, with "secret:NAME" looked up.
pub fn resolve(value: &str) -> String {
    match value.strip_prefix("secret:") {
        Some(key) => std::fs::read_to_string(secrets_file()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v[key].as_str().map(String::from)).unwrap_or_default(),
        None => value.to_string(),
    }
}

fn preset(id: &str) -> Result<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id).ok_or_else(|| anyhow::anyhow!("There's no ready-made connection called {id}. Ready-made: {}.", PRESETS.iter().map(|p| p.id).collect::<Vec<_>>().join(", ")))
}

fn uv_path(engine: &Engine) -> Option<String> {
    let mine = crate::audio::dir(engine).join("bin").join(if cfg!(windows) { "uv.exe" } else { "uv" });
    if mine.is_file() {
        return Some(mine.to_string_lossy().into_owned());
    }
    crate::proc::which("uv")
}

/// Whether what a preset needs is installed, and what to do if not.
fn ready(engine: &Engine, p: &Preset) -> (bool, &'static str) {
    match p.needs {
        "docker" if p.id == "github" => (crate::proc::which("github-mcp-server").is_some() || crate::proc::which("docker").is_some(), "Install Docker Desktop, or put GitHub's github-mcp-server program on your PATH."),
        "npx" => (crate::proc::which("npx").is_some(), "Install Node.js (it includes npx)."),
        "uv" => (uv_path(engine).is_some(), "Ocadox needs uv for this. Set up voices or music once (it downloads uv), or install uv."),
        _ => (true, ""),
    }
}

/// The command for a preset, with your secrets.
fn spec_for(engine: &Engine, p: &Preset, secrets: &serde_json::Map<String, Value>) -> Result<McpServerSpec> {
    let get = |k: &str| secrets.get(k).and_then(Value::as_str).map(|s| s.trim().to_string()).unwrap_or_default();
    for (k, label, _) in p.secrets {
        if get(k).is_empty() {
            bail!("{} needs its {}.", p.name, label.to_lowercase());
        }
    }
    let mut env = std::collections::BTreeMap::new();
    let (command, args): (String, Vec<String>) = match p.id {
        "github" => {
            env.insert("GITHUB_PERSONAL_ACCESS_TOKEN".into(), "secret:GITHUB_PERSONAL_ACCESS_TOKEN".into());
            env.insert("GITHUB_TOOLSETS".into(), "context,repos,issues,pull_requests,actions".into());
            match crate::proc::which("github-mcp-server") {
                Some(bin) => (bin, vec!["stdio".into()]),
                None => (
                    crate::proc::which("docker").unwrap_or_else(|| "docker".into()),
                    ["run", "-i", "--rm", "-e", "GITHUB_PERSONAL_ACCESS_TOKEN", "-e", "GITHUB_TOOLSETS", "ghcr.io/github/github-mcp-server"].map(String::from).to_vec(),
                ),
            }
        }
        "browser" => (crate::proc::which("npx").unwrap_or_else(|| "npx".into()), ["-y", "@playwright/mcp@latest", "--headless"].map(String::from).to_vec()),
        "blender" => (uv_path(engine).unwrap_or_else(|| "uv".into()), ["tool", "run", "mcp-for-blender"].map(String::from).to_vec()),
        "folders" => {
            let folders: Vec<String> = get("FOLDERS").split(';').map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect();
            for f in &folders {
                if !std::path::Path::new(f).is_dir() {
                    bail!("There's no folder {f}.");
                }
            }
            let mut a = vec!["-y".to_string(), "@modelcontextprotocol/server-filesystem".into()];
            a.extend(folders);
            (crate::proc::which("npx").unwrap_or_else(|| "npx".into()), a)
        }
        "notion" => {
            env.insert("NOTION_TOKEN".into(), "secret:NOTION_TOKEN".into());
            (crate::proc::which("npx").unwrap_or_else(|| "npx".into()), ["-y", "@notionhq/notion-mcp-server"].map(String::from).to_vec())
        }
        other => bail!("There's no ready-made connection called {other}."),
    };
    Ok(McpServerSpec { name: p.id.into(), command, url: String::new(), headers: Default::default(), args, env, when: p.when.iter().map(|w| w.to_string()).collect(), max_tools: p.max_tools })
}

pub fn list(engine: &Engine) -> Value {
    let cfg = engine.cfg.read().unwrap();
    let running: Vec<(String, usize)> = engine.mcp_clients().iter().map(|c| (c.name.clone(), c.tools().len())).collect();
    json!({
        "presets": PRESETS.iter().map(|p| {
            let (ok, fix) = ready(engine, p);
            let added = cfg.mcp.iter().any(|m| m.name == p.id);
            json!({"id": p.id, "name": p.name, "what": p.what, "note": p.note, "ready": ok, "fix": if ok { "" } else { fix },
                   "secrets": p.secrets.iter().map(|(k, l, w)| json!({"key": k, "label": l, "where": w})).collect::<Vec<_>>(),
                   "added": added, "tools": running.iter().find(|r| r.0 == p.id).map(|r| r.1)})
        }).collect::<Vec<_>>(),
        "others": cfg.mcp.iter().filter(|m| !PRESETS.iter().any(|p| p.id == m.name)).map(|m| json!({"name": m.name, "hosted": !m.url.is_empty(), "tools": running.iter().find(|r| r.0 == m.name).map(|r| r.1)})).collect::<Vec<_>>(),
    })
}

/// Add (or replace) a ready-made connection, save it, and start it.
pub async fn add(engine: &std::sync::Arc<Engine>, id: &str, secrets: &serde_json::Map<String, Value>) -> Result<Value> {
    let p = preset(id)?;
    let (ok, fix) = ready(engine, p);
    if !ok {
        bail!("{} can't run yet: {fix}", p.name);
    }
    let spec = spec_for(engine, p, secrets)?;
    for (k, _, _) in p.secrets {
        if *k != "FOLDERS" {
            save_secret(k, secrets.get(*k).and_then(Value::as_str).unwrap_or("").trim())?;
        }
    }
    // Start it first, so a wrong token or a missing program says so now.
    let ws = engine.cfg.read().unwrap().workspace.clone();
    let client = crate::mcp::McpClient::start(&spec, &ws).await.map_err(|e| anyhow::anyhow!("{} didn't start: {e}", p.name))?;
    let tools = client.tools().len();
    save_spec(engine, &spec, std::sync::Arc::new(client));
    Ok(json!({"id": id, "tools": tools}))
}

pub fn remove(engine: &Engine, name: &str) -> Result<()> {
    let had = engine.cfg.read().unwrap().mcp.iter().any(|m| m.name == name);
    if !had {
        bail!("There's no connection called {name}.");
    }
    engine.cfg.write().unwrap().mcp.retain(|m| m.name != name);
    engine.cfg.read().unwrap().persist(|raw| {
        if let Some(a) = raw["mcp"].as_array_mut() {
            a.retain(|m| m["name"] != name);
        }
    });
    engine.mcp.lock().unwrap().retain(|c| c.name != name);
    Ok(())
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase().split(|c: char| !(c.is_alphanumeric() || c == '#' || c == '-')).filter(|w| w.len() > 1).map(String::from).collect()
}

/// Whether a task is about a connection: one of its words (or phrases) is in it.
pub fn relevant(when: &[String], name: &str, text: &str) -> bool {
    if when.is_empty() {
        return true;
    }
    let lower = text.to_lowercase();
    let ws = words(text);
    lower.contains(&format!("#{name}")) || when.iter().any(|w| if w.contains(' ') { lower.contains(w.as_str()) } else { ws.iter().any(|x| x == w) })
}

/// The tools that fit a task best, when a connection has more than `max`.
pub fn best_tools(tools: Vec<Value>, max: usize, text: &str) -> Vec<Value> {
    if max == 0 || tools.len() <= max {
        return tools;
    }
    let task: std::collections::HashSet<String> = words(text).into_iter().map(|w| w.trim_end_matches('s').to_string()).collect();
    let mut scored: Vec<(usize, usize, Value)> = tools
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let about = format!("{} {}", t["name"].as_str().unwrap_or("").replace('_', " "), t["description"].as_str().unwrap_or(""));
            let hits = words(&about).into_iter().map(|w| w.trim_end_matches('s').to_string()).filter(|w| task.contains(w)).count();
            (hits, i, t)
        })
        .collect();
    // Most matches first; ties keep the server's own order.
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut keep: Vec<(usize, Value)> = scored.into_iter().take(max).map(|(_, i, t)| (i, t)).collect();
    keep.sort_by_key(|k| k.0);
    keep.into_iter().map(|k| k.1).collect()
}

// ---------------------------------------------------------------- any server from the registry

/// One way to run a registry server, simplified for people.
fn how(pkg: &Value) -> Option<&'static str> {
    if pkg["transport"]["type"].as_str().is_some_and(|t| t != "stdio") {
        return None;
    }
    match pkg["registryType"].as_str()? {
        "npm" => Some("npx"),
        "pypi" => Some("uv"),
        "oci" => Some("docker"),
        _ => None,
    }
}

/// A short local name for a registry server: "io.github.acme/slack-mcp" → "slack".
pub fn short_name(full: &str) -> String {
    let last = full.rsplit('/').next().unwrap_or(full).to_lowercase();
    let parts: Vec<&str> = last.split(['-', '_', '.', ' ']).filter(|p| !p.is_empty() && !["mcp", "server", "mcpserver"].contains(p)).collect();
    let n = if parts.is_empty() { last.clone() } else { parts.join("-") };
    n.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect()
}

fn inputs(list: &Value, kind: &str) -> Vec<Value> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["isRequired"].as_bool().unwrap_or(false) || v["isSecret"].as_bool().unwrap_or(false))
        .map(|v| json!({"key": v["name"].as_str().or(v["valueHint"].as_str()).unwrap_or(""), "label": v["description"].as_str().or(v["name"].as_str()).unwrap_or(""), "secret": v["isSecret"].as_bool().unwrap_or(false), "default": v["default"].clone(), "kind": kind}))
        .filter(|v| !v["key"].as_str().unwrap_or("").is_empty())
        .collect()
}

/// Search the MCP Registry. Each result says how it would run on this
/// computer (npx, uv or docker) or that it's hosted, and what it asks for.
pub async fn search(engine: &Engine, query: &str) -> Result<Value> {
    let base = engine.cfg.read().unwrap().mcp_registry.trim_end_matches('/').to_string();
    let mut url = reqwest::Url::parse(&format!("{base}/v0/servers")).map_err(|_| anyhow::anyhow!("mcp_registry isn't a web address."))?;
    url.query_pairs_mut().append_pair("search", query.trim()).append_pair("limit", "30").append_pair("version", "latest");
    crate::net::check(engine.offline.load(std::sync::atomic::Ordering::SeqCst), url.as_str(), "the MCP Registry")?;
    let r: Value = reqwest::Client::new().get(url).timeout(std::time::Duration::from_secs(20)).send().await?.error_for_status()?.json().await?;
    let mut out = vec![];
    for item in r["servers"].as_array().into_iter().flatten() {
        let s = if item["server"].is_object() { &item["server"] } else { item };
        let name = s["name"].as_str().unwrap_or("").to_string();
        let mut ways = vec![];
        for p in s["packages"].as_array().into_iter().flatten() {
            if let Some(h) = how(p) {
                let mut ask = inputs(&p["environmentVariables"], "env");
                ask.extend(inputs(&p["packageArguments"], "arg"));
                ways.push(json!({"how": h, "ready": need_ok(engine, h), "ask": ask}));
            }
        }
        for rm in s["remotes"].as_array().into_iter().flatten() {
            if rm["type"].as_str() == Some("streamable-http") {
                ways.push(json!({"how": "hosted", "ready": true, "url": rm["url"], "ask": inputs(&rm["headers"], "header")}));
            }
        }
        if ways.is_empty() {
            continue;
        }
        out.push(json!({"name": name, "short": short_name(&name), "description": s["description"], "version": s["version"], "ways": ways}));
    }
    Ok(json!(out))
}

fn need_ok(engine: &Engine, how: &str) -> bool {
    match how {
        "npx" => crate::proc::which("npx").is_some(),
        "uv" => uv_path(engine).is_some(),
        "docker" => crate::proc::which("docker").is_some(),
        _ => true,
    }
}

/// Install a registry server: `how` picks the way ("npx", "uv", "docker" or
/// "hosted"), `values` answers what it asked for. Saved, started and kept
/// small for local models like the ready-made ones.
pub async fn install(engine: &std::sync::Arc<Engine>, name: &str, how: &str, values: &serde_json::Map<String, Value>) -> Result<Value> {
    let base = engine.cfg.read().unwrap().mcp_registry.trim_end_matches('/').to_string();
    let mut url = reqwest::Url::parse(&format!("{base}/v0/servers")).map_err(|_| anyhow::anyhow!("mcp_registry isn't a web address."))?;
    url.query_pairs_mut().append_pair("search", name).append_pair("version", "latest");
    crate::net::check(engine.offline.load(std::sync::atomic::Ordering::SeqCst), url.as_str(), "the MCP Registry")?;
    let r: Value = reqwest::Client::new().get(url).timeout(std::time::Duration::from_secs(20)).send().await?.error_for_status()?.json().await?;
    let s = r["servers"].as_array().into_iter().flatten().map(|i| if i["server"].is_object() { i["server"].clone() } else { i.clone() }).find(|s| s["name"] == name).ok_or_else(|| anyhow::anyhow!("The MCP Registry has no server called {name}."))?;
    let short = short_name(name);
    if short.is_empty() {
        bail!("{name} has no usable name.");
    }
    let val = |k: &str| values.get(k).and_then(Value::as_str).map(|v| v.trim().to_string()).unwrap_or_default();
    let mut env = std::collections::BTreeMap::new();
    let mut headers = std::collections::BTreeMap::new();
    let (mut command, mut args, mut hosted_url) = (String::new(), Vec::<String>::new(), String::new());
    // Answers: secrets go to the secrets file, the rest into the config.
    let keep = |k: &str, secret: bool, kind: &str, def: &Value| -> Result<Option<String>> {
        let v = val(k);
        let v = if v.is_empty() { def.as_str().unwrap_or("").to_string() } else { v };
        if v.is_empty() {
            return Ok(None);
        }
        if secret {
            let key = format!("{}_{}", short.to_uppercase().replace('-', "_"), k.to_uppercase().replace(['-', ' '], "_"));
            save_secret(&key, &v)?;
            let r = format!("secret:{key}");
            if kind == "header" && k.eq_ignore_ascii_case("authorization") && !v.contains(' ') {
                // A bare token: send it as a bearer token.
                save_secret(&key, &format!("Bearer {v}"))?;
            }
            Ok(Some(r))
        } else {
            Ok(Some(v))
        }
    };
    if how == "hosted" {
        let rm = s["remotes"].as_array().into_iter().flatten().find(|r| r["type"] == "streamable-http").ok_or_else(|| anyhow::anyhow!("{name} has no hosted server Ocadox can use."))?;
        hosted_url = rm["url"].as_str().unwrap_or("").to_string();
        for h in rm["headers"].as_array().into_iter().flatten() {
            let k = h["name"].as_str().unwrap_or("");
            match keep(k, h["isSecret"].as_bool().unwrap_or(false), "header", &h["value"])? {
                Some(v) => {
                    headers.insert(k.to_string(), v);
                }
                // No token for Authorization: sign in through the browser instead.
                None if h["isRequired"].as_bool().unwrap_or(false) && !k.eq_ignore_ascii_case("authorization") => bail!("{name} needs {k}."),
                None => {}
            }
        }
    } else {
        let p = s["packages"].as_array().into_iter().flatten().find(|p| how_of(p) == Some(how)).ok_or_else(|| anyhow::anyhow!("{name} can't run with {how}."))?;
        if !need_ok(engine, how) {
            bail!("{} isn't installed on this computer.", match how { "npx" => "Node.js (npx)", "uv" => "uv", _ => "Docker" });
        }
        let id = p["identifier"].as_str().unwrap_or("");
        let ver = p["version"].as_str().unwrap_or("");
        for v in p["environmentVariables"].as_array().into_iter().flatten() {
            let k = v["name"].as_str().unwrap_or("");
            match keep(k, v["isSecret"].as_bool().unwrap_or(false), "env", &v["default"])? {
                Some(x) => {
                    env.insert(k.to_string(), x);
                }
                None if v["isRequired"].as_bool().unwrap_or(false) => bail!("{name} needs {k}."),
                None => {}
            }
        }
        let mut pargs = vec![];
        for a in p["packageArguments"].as_array().into_iter().flatten() {
            let key = a["name"].as_str().or(a["valueHint"].as_str()).unwrap_or("");
            let v = { let x = val(key); if x.is_empty() { a["value"].as_str().or(a["default"].as_str()).unwrap_or("").to_string() } else { x } };
            if v.is_empty() {
                if a["isRequired"].as_bool().unwrap_or(false) {
                    bail!("{name} needs {key}.");
                }
                continue;
            }
            if a["type"] == "named" {
                pargs.push(a["name"].as_str().unwrap_or("").to_string());
            }
            pargs.push(v);
        }
        match how {
            "npx" => {
                command = crate::proc::which("npx").unwrap_or_else(|| "npx".into());
                args = vec!["-y".into(), if ver.is_empty() { id.to_string() } else { format!("{id}@{ver}") }];
            }
            "uv" => {
                command = uv_path(engine).unwrap_or_else(|| "uv".into());
                args = vec!["tool".into(), "run".into(), if ver.is_empty() { id.to_string() } else { format!("{id}=={ver}") }];
            }
            _ => {
                command = crate::proc::which("docker").unwrap_or_else(|| "docker".into());
                args = vec!["run".into(), "-i".into(), "--rm".into()];
                for k in env.keys() {
                    args.push("-e".into());
                    args.push(k.clone());
                }
                args.push(if ver.is_empty() || id.contains(':') { id.to_string() } else { format!("{id}:{ver}") });
            }
        }
        args.extend(pargs);
    }
    let mut when: Vec<String> = short.split('-').filter(|w| w.len() > 2).map(String::from).collect();
    when.push(format!("#{short}"));
    let spec = McpServerSpec { name: short.clone(), command, url: hosted_url, headers, args, env, when, max_tools: 15 };
    if how == "hosted" {
        return connect_hosted(engine, spec).await;
    }
    let ws = engine.cfg.read().unwrap().workspace.clone();
    let offline = engine.offline.load(std::sync::atomic::Ordering::SeqCst);
    let client = crate::mcp::McpClient::start_with(&spec, &ws, offline).await.map_err(|e| anyhow::anyhow!("{name} didn't start: {e}"))?;
    let tools = client.tools().len();
    save_spec(engine, &spec, std::sync::Arc::new(client));
    Ok(json!({"name": short, "tools": tools, "hosted": how == "hosted"}))
}

/// Add a hosted server by its address, with an optional token (sent as a
/// bearer token, kept in the secrets file).
pub async fn add_url(engine: &std::sync::Arc<Engine>, name: &str, url: &str, token: &str) -> Result<Value> {
    let short = short_name(name);
    if short.is_empty() {
        bail!("Give the connection a name.");
    }
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        bail!("Give the server's address, starting with https://.");
    }
    let mut headers = std::collections::BTreeMap::new();
    if !token.trim().is_empty() {
        let key = format!("{}_TOKEN", short.to_uppercase().replace('-', "_"));
        let t = token.trim();
        save_secret(&key, &if t.contains(' ') { t.to_string() } else { format!("Bearer {t}") })?;
        headers.insert("Authorization".to_string(), format!("secret:{key}"));
    }
    let spec = McpServerSpec { name: short.clone(), command: String::new(), url: url.trim().to_string(), headers, args: vec![], env: Default::default(), when: vec![short.clone(), format!("#{short}")], max_tools: 15 };
    connect_hosted(engine, spec).await
}

/// Start a hosted server; if it wants a browser sign-in and has no token,
/// sign in (opens the browser) and try again.
async fn connect_hosted(engine: &std::sync::Arc<Engine>, mut spec: McpServerSpec) -> Result<Value> {
    let ws = engine.cfg.read().unwrap().workspace.clone();
    let offline = engine.offline.load(std::sync::atomic::Ordering::SeqCst);
    let client = match crate::mcp::McpClient::start_with(&spec, &ws, offline).await {
        Ok(c) => c,
        Err(e) if e.to_string().contains("(401)") => {
            crate::oauth::login(engine, &spec.name, &spec.url).await?;
            spec.headers.insert("Authorization".into(), format!("oauth:{}", spec.name));
            crate::mcp::McpClient::start_with(&spec, &ws, offline).await.map_err(|e| anyhow::anyhow!("{} didn't connect after signing in: {e}", spec.name))?
        }
        Err(e) => bail!("{} didn't connect: {e}", spec.name),
    };
    let tools = client.tools().len();
    let signed = spec.headers.values().any(|v| v.starts_with("oauth:"));
    save_spec(engine, &spec, std::sync::Arc::new(client));
    Ok(json!({"name": spec.name, "tools": tools, "hosted": true, "signed_in": signed}))
}

/// Sign in again to a hosted connection (when its sign-in ran out).
pub async fn login(engine: &std::sync::Arc<Engine>, name: &str) -> Result<Value> {
    let spec = engine.cfg.read().unwrap().mcp.iter().find(|m| m.name == name).cloned().ok_or_else(|| anyhow::anyhow!("There's no connection called {name}."))?;
    if spec.url.is_empty() {
        bail!("{name} runs on this computer; it has no sign-in.");
    }
    crate::oauth::login(engine, name, &spec.url).await?;
    let mut spec = spec;
    spec.headers.retain(|k, _| !k.eq_ignore_ascii_case("authorization"));
    spec.headers.insert("Authorization".into(), format!("oauth:{name}"));
    connect_hosted(engine, spec).await
}

fn how_of(p: &Value) -> Option<&'static str> {
    how(p)
}

fn save_spec(engine: &Engine, spec: &McpServerSpec, client: std::sync::Arc<crate::mcp::McpClient>) {
    {
        let mut c = engine.cfg.write().unwrap();
        c.mcp.retain(|m| m.name != spec.name);
        c.mcp.push(spec.clone());
    }
    let saved = serde_json::to_value(spec).unwrap_or_default();
    let name = spec.name.clone();
    engine.cfg.read().unwrap().persist(|raw| {
        let mut list: Vec<Value> = raw["mcp"].as_array().cloned().unwrap_or_default();
        list.retain(|m| m["name"] != name.as_str());
        list.push(saved.clone());
        raw["mcp"] = json!(list);
    });
    let mut m = engine.mcp.lock().unwrap();
    m.retain(|c| c.name != spec.name);
    m.push(client);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_when_the_task_is_about_it() {
        let when: Vec<String> = ["issue", "pull request"].map(String::from).to_vec();
        assert!(relevant(&when, "github", "Close the issue about saves"));
        assert!(relevant(&when, "github", "Open a pull request for this"));
        assert!(relevant(&when, "github", "do it #github"));
        assert!(!relevant(&when, "github", "Add a pause menu"));
        assert!(!relevant(&when, "github", "fix the tissue texture"));
        assert!(relevant(&[], "folders", "anything"));
    }

    #[test]
    fn short_names() {
        assert_eq!(short_name("io.github.acme/slack-mcp-server"), "slack");
        assert_eq!(short_name("com.example/Linear_MCP"), "linear");
        assert_eq!(short_name("ai.x/weather-tools"), "weather-tools");
    }

    #[test]
    fn keeps_the_tools_that_fit() {
        let tools: Vec<Value> = ["get_me", "list_issues", "create_issue", "list_releases", "get_file_contents", "merge_pull_request"].iter().map(|n| json!({"name": n, "description": ""})).collect();
        let kept = best_tools(tools, 2, "create an issue for the crash");
        let names: Vec<&str> = kept.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["list_issues", "create_issue"]);
    }
}
