//! The tools a specialist can call. Every call is one JSON object:
//!   {"tool": "<name>", "args": {...}}

use crate::mcp::McpClient;
use crate::proc;
use crate::repair::ToolSpec;
use crate::run::Run;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_RESULT: usize = 6000;

const BUILTIN: [(&str, &str, &str, &[&str]); 14] = [
    ("list_files", "List files under a folder (recursive, skips .git and build folders).", r#"{"path": "."}"#, &[]),
    ("read_file", "Read a file. Optional 1-based line range.", r#"{"path": "src/main.rs", "start": 1, "end": 120}"#, &["path"]),
    ("search", "Search file contents with a regular expression.", r#"{"pattern": "fn login", "path": "."}"#, &["pattern"]),
    ("find_symbol", "Where a function, class or type is defined, and every place it's used.", r#"{"name": "login"}"#, &["name"]),
    ("lookup", "Ask the language server about a symbol in a file: its definition, every reference, its type, or implementations. More exact than find_symbol when names repeat.", r#"{"symbol": "save", "path": "src/store.py", "line": 42, "what": "definition"}"#, &["symbol", "path"]),
    ("find_code", "Find code by what it does, when you don't know its name.", r#"{"query": "where passwords are checked"}"#, &["query"]),
    ("docs", "Look up a library's real API at the exact version this project uses (READMEs and public signatures with their doc comments). Use it before calling a library function you're not sure about.", r#"{"package": "serde_json", "query": "parse a string into a value"}"#, &["query"]),
    ("write_file", "Create or overwrite a whole file.", r#"{"path": "src/new.rs", "content": "..."}"#, &["path", "content"]),
    ("edit_file", "Replace one exact snippet in a file. \"find\" must match exactly once.", r#"{"path": "src/a.rs", "find": "old text", "replace": "new text"}"#, &["path", "find", "replace"]),
    ("run_command", "Run a shell command in the project (sandboxed, may need approval).", r#"{"command": "cargo test"}"#, &["command"]),
    ("browser", "Open a page from the project (or localhost) in a real headless browser and use it: open, click, type, press, wait_for, text, eval. Returns what happened, the page text and any console errors.", r##"{"actions": [{"open": "index.html"}, {"click": "#start"}, {"type": ["#name", "Ada"]}, {"press": "Enter"}, {"text": "main"}]}"##, &["actions"]),
    ("ask", "Ask another of your team's models for help and get its answer: lobe \"reason\" to think a problem through, \"vision\" to look at images or screenshots (name them in files), \"fast\" for quick writing, \"plan\" to order a big job.", r#"{"lobe": "reason", "question": "Why does the login test fail with a 302?", "files": ["src/auth.py"]}"#, &["lobe", "question"]),
    ("note", "Leave a note on the shared task board for later steps.", r#"{"text": "Auth lives in src/auth.rs"}"#, &["text"]),
    ("finish", "End this step with a one or two sentence summary of what you did.", r#"{"summary": "..."}"#, &["summary"]),
];

pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub args: String,
    pub required: Vec<String>,
}

pub fn specs(mcp: &[Arc<McpClient>]) -> Vec<ToolInfo> {
    let mut v: Vec<ToolInfo> = BUILTIN
        .iter()
        .map(|(n, d, a, r)| ToolInfo { name: n.to_string(), description: d.to_string(), args: a.to_string(), required: r.iter().map(|s| s.to_string()).collect() })
        .collect();
    for c in mcp {
        for t in c.tools() {
            v.push(ToolInfo {
                name: format!("{}.{}", c.name, t["name"].as_str().unwrap_or("")),
                description: t["description"].as_str().unwrap_or("").to_string(),
                args: t["inputSchema"]["properties"].to_string(),
                required: t["inputSchema"]["required"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
            });
        }
    }
    v
}

pub fn repair_specs(specs: &[ToolInfo]) -> Vec<(String, ToolSpec)> {
    specs.iter().map(|s| (s.name.clone(), ToolSpec { required: s.required.clone() })).collect()
}

pub fn describe(specs: &[ToolInfo]) -> String {
    specs.iter().map(|s| format!("- {}: {} args: {}\n", s.name, s.description, s.args)).collect()
}

/// Run a tool. Returns (ok, result text).
pub async fn call(engine: &crate::engine::Engine, run: &Arc<Run>, mcp: &[Arc<McpClient>], tool: &str, args: &Map<String, Value>, caller: Option<&str>) -> (bool, String) {
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let n = |k: &str| args.get(k).and_then(Value::as_u64);
    let root = run.sandbox.root();
    let r: Result<String, String> = match tool {
        "list_files" => list_files(&root, &s("path")),
        "read_file" => read_file(&root, &s("path"), n("start").unwrap_or(1), n("end")),
        "search" => search(&root, &s("pattern"), &s("path")).await,
        "find_symbol" => {
            let cache = engine.cfg.read().unwrap().state_dir().join("index");
            let (r, name) = (root.clone(), s("name"));
            Ok(tokio::task::spawn_blocking(move || crate::symbols::find_symbol(&r, Some(&cache), &name)).await.unwrap_or_default())
        }
        "find_code" => Ok(crate::search::find_text(engine, &root, &s("query")).await),
        "ask" => crate::helpers::ask(engine, run, caller, args).await.map_err(|e| e.to_string()),
        "lookup" => {
            let what = Some(s("what")).filter(|w| !w.is_empty()).unwrap_or_else(|| "definition".into());
            let line = args.get("line").and_then(|l| l.as_u64().or_else(|| l.as_str().and_then(|x| x.parse().ok()))).map(|l| l as usize);
            match crate::lsp::lookup(Path::new(&root), &s("path"), &s("symbol"), line, &what).await {
                Ok(t) => Ok(t),
                // No server for this language (or it failed): the tree-sitter index still knows names.
                Err(e) => {
                    let cache = engine.cfg.read().unwrap().state_dir().join("index");
                    let (r, name) = (root.clone(), s("symbol"));
                    let found = tokio::task::spawn_blocking(move || crate::symbols::find_symbol(&r, Some(&cache), &name)).await.unwrap_or_default();
                    Ok(format!("(No language server answered: {e}. From the code index instead.)\n{found}"))
                }
            }
        }
        "docs" => {
            let (ws, state) = {
                let c = engine.cfg.read().unwrap();
                (c.workspace.clone(), c.state_dir())
            };
            let (p, q) = (s("package"), s("query"));
            Ok(tokio::task::spawn_blocking(move || crate::docs::search(&ws, &state, &p, &q)).await.unwrap_or_default())
        }
        "browser" => crate::browser::tool(crate::browser::browser_path(engine), &root, args).await.map_err(|e| e.to_string()),
        "write_file" | "edit_file" => {
            let r = if tool == "write_file" { write_file(&root, &s("path"), &s("content")) } else { edit_file(&root, &s("path"), &s("find"), &s("replace")) };
            match r {
                Ok(mut msg) => {
                    let path = s("path");
                    if let Some(h) = crate::hooks::after_edit(engine, run, &path).await {
                        msg.push_str(&format!("\n\n{h}"));
                    }
                    if let Some(d) = crate::diagnostics::check(engine, run, &path).await {
                        msg.push_str(&format!("\n\n{d}"));
                    }
                    Ok(msg)
                }
                Err(e) => Err(e),
            }
        }
        "run_command" => match crate::hooks::before_command(engine, run, &s("command")).await {
            Some(blocked) => Err(blocked),
            None => Ok(run_command(run, &s("command")).await),
        },
        "note" => Ok(run.board.lock().unwrap().note(&s("text"))),
        "finish" => Ok("ok".into()),
        _ => {
            match mcp.iter().find(|c| tool.starts_with(&format!("{}.", c.name))) {
                Some(c) => c.call(&tool[c.name.len() + 1..], args).await.map_err(|e| e.to_string()),
                None => Err(format!("Unknown tool {tool}.")),
            }
        }
    };
    match r {
        Ok(t) => (true, clip(t)),
        Err(e) => (false, e),
    }
}

fn clip(s: String) -> String {
    if s.len() <= MAX_RESULT {
        return s;
    }
    let mut cut = MAX_RESULT;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n[cut at {MAX_RESULT} characters]", &s[..cut])
}

/// Resolve a project-relative path, refusing anything outside the project or in .git.
pub fn resolve(root: &str, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.replace('\\', "/");
    let mut parts: Vec<&str> = vec![];
    for p in rel.trim_start_matches('/').split('/') {
        match p {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(format!("\"{rel}\" points outside the project."));
                }
            }
            x => parts.push(x),
        }
    }
    if parts.first() == Some(&".git") {
        return Err("The .git folder is off limits.".into());
    }
    let mut p = PathBuf::from(root);
    for x in parts {
        p.push(x);
    }
    Ok(p)
}

/// All project files (absolute paths), skipping VCS, state and build folders.
pub fn project_files(dir: &Path) -> Vec<String> {
    const SKIP: [&str; 10] = [".git", ".lobe", "node_modules", "vendor", "dist", "build", "target", ".venv", "__pycache__", ".idea"];
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            match e.file_type() {
                Ok(t) if t.is_dir() => {
                    if !SKIP.contains(&name.as_str()) {
                        stack.push(p);
                    }
                }
                Ok(t) if t.is_file() => out.push(p.to_string_lossy().into_owned()),
                _ => {}
            }
        }
        if out.len() > 20_000 {
            break;
        }
    }
    out.sort();
    out
}

/// `p` relative to `root`, always with forward slashes.
pub fn rel_of(root: &str, p: &str) -> String {
    Path::new(p).strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| p.to_string())
}

fn list_files(root: &str, rel: &str) -> Result<String, String> {
    let dir = resolve(root, if rel.is_empty() { "." } else { rel })?;
    let files = project_files(&dir);
    let list: Vec<String> = files.iter().map(|f| rel_of(root, f)).collect();
    if list.is_empty() {
        return Ok("(empty)".into());
    }
    if list.len() > 400 {
        return Ok(format!("{}\n… and {} more", list[..400].join("\n"), list.len() - 400));
    }
    Ok(list.join("\n"))
}

fn read_file(root: &str, rel: &str, start: u64, end: Option<u64>) -> Result<String, String> {
    let p = resolve(root, rel)?;
    let text = std::fs::read_to_string(&p).map_err(|_| format!("{rel} doesn't exist or isn't text."))?;
    let lines: Vec<&str> = text.lines().collect();
    let start = start.max(1) as usize;
    let end = (end.map(|e| e as usize).unwrap_or(start + 299)).min(lines.len());
    let mut out = String::new();
    for i in start..=end {
        if let Some(l) = lines.get(i - 1) {
            out.push_str(&format!("{i:>5}  {l}\n"));
        }
    }
    if end < lines.len() {
        out.push_str(&format!("… file has {} lines; read more with start={}", lines.len(), end + 1));
    }
    Ok(if out.is_empty() { "(empty file)".into() } else { out })
}

async fn search(root: &str, pattern: &str, rel: &str) -> Result<String, String> {
    let dir = resolve(root, if rel.is_empty() { "." } else { rel })?;
    if proc::which("rg").is_some() {
        let d = dir.to_string_lossy().into_owned();
        let r = proc::run_str(&["rg", "-n", "--max-count", "20", "-g", "!.lobe", "-e", pattern, &d], None, 20).await;
        let r_root = root.trim_end_matches(['/', '\\']);
        let out = r.out.replace(&format!("{r_root}/"), "").replace(&format!("{r_root}\\"), "");
        return Ok(if out.trim().is_empty() { "No matches.".into() } else { out });
    }
    let re = regex::Regex::new(pattern).map_err(|e| format!("Bad pattern: {e}"))?;
    let mut hits = vec![];
    'outer: for f in project_files(&dir) {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        for (i, line) in text.lines().enumerate() {
            if re.is_match(line) {
                hits.push(format!("{}:{}:{}", rel_of(root, &f), i + 1, line.trim_end()));
                if hits.len() >= 200 {
                    break 'outer;
                }
            }
        }
    }
    Ok(if hits.is_empty() { "No matches.".into() } else { hits.join("\n") })
}

fn write_file(root: &str, rel: &str, content: &str) -> Result<String, String> {
    let p = resolve(root, rel)?;
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let existed = p.exists();
    std::fs::write(&p, content).map_err(|e| e.to_string())?;
    Ok(format!("{} {rel} ({} lines).", if existed { "Overwrote" } else { "Created" }, content.lines().count().max(1)))
}

fn edit_file(root: &str, rel: &str, find: &str, replace: &str) -> Result<String, String> {
    let p = resolve(root, rel)?;
    let src = std::fs::read_to_string(&p).map_err(|_| format!("{rel} doesn't exist. Use write_file to create it."))?;
    if find.is_empty() {
        return Err("\"find\" can't be empty.".into());
    }
    let count = src.matches(find).count();
    if count == 0 {
        let first = find.lines().next().unwrap_or("").trim();
        let hint = src
            .lines()
            .enumerate()
            .find(|(_, l)| !first.is_empty() && similarity(l.trim(), first) > 0.7)
            .map(|(n, l)| format!(" The closest line is {rel}:{}: {}", n + 1, l.trim()))
            .unwrap_or_default();
        return Err(format!("\"find\" text wasn't found in {rel}. Read the file and copy the text exactly.{hint}"));
    }
    if count > 1 {
        return Err(format!("\"find\" matches {count} places in {rel}. Include more surrounding lines so it matches once."));
    }
    std::fs::write(&p, src.replacen(find, replace, 1)).map_err(|e| e.to_string())?;
    Ok(format!("Edited {rel}."))
}

/// Share of characters of `b` found in order in `a` (cheap fuzzy match for hints).
fn similarity(a: &str, b: &str) -> f64 {
    if b.is_empty() {
        return 0.0;
    }
    let mut it = a.chars();
    let hits = b.chars().filter(|c| it.any(|x| x == *c)).count();
    hits as f64 / b.chars().count() as f64
}

async fn run_command(run: &Run, command: &str) -> String {
    let (r, denied) = run.sandbox.command(command, 180, false).await;
    if denied {
        return "The user denied this command. Try a different approach or finish.".into();
    }
    let mut out = r.out.trim().to_string();
    if !r.err.trim().is_empty() {
        out.push_str("\n[stderr]\n");
        out.push_str(r.err.trim());
    }
    let tail: String = if out.len() > MAX_RESULT {
        let mut cut = out.len() - MAX_RESULT;
        while !out.is_char_boundary(cut) {
            cut += 1;
        }
        format!("…{}", &out[cut..])
    } else {
        out
    };
    format!("Exit code {}{}\n{tail}", r.code, if r.timed_out { " (timed out)" } else { "" })
}
