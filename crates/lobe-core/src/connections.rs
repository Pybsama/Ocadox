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
        note: "Notion's local server still works but Notion no longer maintains it; it points people to its hosted one, which Lobe doesn't use.",
    },
];

/// Tokens are kept out of lobe.config.json (which can end up in a repo), in
/// ~/.lobe/secrets.json; the config only says "secret:NAME".
pub fn secrets_file() -> std::path::PathBuf {
    if let Some(f) = std::env::var_os("LOBE_SECRETS_FILE") {
        return f.into();
    }
    let h = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    h.join(".lobe").join("secrets.json")
}

fn save_secret(key: &str, value: &str) -> Result<()> {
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
        "uv" => (uv_path(engine).is_some(), "Lobe needs uv for this. Set up voices or music once (it downloads uv), or install uv."),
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
    Ok(McpServerSpec { name: p.id.into(), command, args, env, when: p.when.iter().map(|w| w.to_string()).collect(), max_tools: p.max_tools })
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
        "others": cfg.mcp.iter().filter(|m| !PRESETS.iter().any(|p| p.id == m.name)).map(|m| json!({"name": m.name, "tools": running.iter().find(|r| r.0 == m.name).map(|r| r.1)})).collect::<Vec<_>>(),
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
    {
        let mut c = engine.cfg.write().unwrap();
        c.mcp.retain(|m| m.name != spec.name);
        c.mcp.push(spec.clone());
    }
    let saved = serde_json::to_value(&spec)?;
    engine.cfg.read().unwrap().persist(|raw| {
        let mut list: Vec<Value> = raw["mcp"].as_array().cloned().unwrap_or_default();
        list.retain(|m| m["name"] != id);
        list.push(saved.clone());
        raw["mcp"] = json!(list);
    });
    {
        let mut m = engine.mcp.lock().unwrap();
        m.retain(|c| c.name != id);
        m.push(std::sync::Arc::new(client));
    }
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
    fn keeps_the_tools_that_fit() {
        let tools: Vec<Value> = ["get_me", "list_issues", "create_issue", "list_releases", "get_file_contents", "merge_pull_request"].iter().map(|n| json!({"name": n, "description": ""})).collect();
        let kept = best_tools(tools, 2, "create an issue for the crash");
        let names: Vec<&str> = kept.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["list_issues", "create_issue"]);
    }
}
