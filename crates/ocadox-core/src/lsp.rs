//! Language-server lookups: the `lookup` tool.
//!
//! Tree-sitter finds names; a language server knows what they mean: which
//! `save` a call actually goes to, every real reference, the type of a value.
//! When a server for the language is installed, Ocadox starts it on first use
//! (one per language per project, kept running) and asks it. When none is,
//! the tool answers from the tree-sitter index instead.
//!
//! Small models are bad at columns, so the tool takes a symbol name and a file
//! (and optionally a line) and finds the position itself.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;

/// File extensions, language name, and server commands to try in order.
pub type ServerEntry = (&'static [&'static str], &'static str, &'static [&'static [&'static str]]);

/// Language servers Ocadox knows, by file extension. The first one installed wins.
pub const SERVERS: &[ServerEntry] = &[
    (&["rs"], "rust", &[&["rust-analyzer"]]),
    (&["py"], "python", &[&["pyright-langserver", "--stdio"], &["basedpyright-langserver", "--stdio"], &["pylsp"]]),
    (&["ts", "tsx", "js", "jsx", "mjs", "cjs"], "typescript", &[&["typescript-language-server", "--stdio"]]),
    (&["go"], "go", &[&["gopls"]]),
    (&["php"], "php", &[&["intelephense", "--stdio"], &["phpactor", "language-server"]]),
    (&["c", "h", "cc", "cpp", "hpp", "cxx"], "cpp", &[&["clangd"]]),
];

fn language_id(ext: &str) -> &'static str {
    match ext {
        "rs" => "rust",
        "py" => "python",
        "ts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "go" => "go",
        "php" => "php",
        "c" | "h" => "c",
        _ => "cpp",
    }
}

/// The server command for a file, if one is installed.
pub fn server_for(path: &str) -> Option<(&'static str, Vec<String>)> {
    let ext = Path::new(path).extension()?.to_str()?.to_lowercase();
    let (_, lang, cmds) = SERVERS.iter().find(|(exts, _, _)| exts.contains(&ext.as_str()))?;
    for c in cmds.iter() {
        if let Some(bin) = crate::proc::which(c[0]) {
            // rustup installs a rust-analyzer shim even without the component.
            if c[0] == "rust-analyzer" && crate::proc::no_window_std(&mut std::process::Command::new(&bin)).arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
                continue;
            }
            let mut v = vec![bin];
            v.extend(c[1..].iter().map(|s| s.to_string()));
            return Some((lang, v));
        }
    }
    None
}

/// Which languages in this project have a server installed.
pub fn available() -> Vec<Value> {
    SERVERS
        .iter()
        .map(|(exts, lang, _)| json!({"language": lang, "server": server_for(&format!("x.{}", exts[0])).map(|s| s.1[0].clone())}))
        .collect()
}

struct Server {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next_id: i64,
    opened: HashMap<String, i64>,
    started: Instant,
    root: PathBuf,
}

type Pool = StdMutex<HashMap<(PathBuf, &'static str), Arc<Mutex<Server>>>>;

fn pool() -> &'static Pool {
    static P: OnceLock<Pool> = OnceLock::new();
    P.get_or_init(Default::default)
}

fn uri(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = if s.starts_with('/') { s } else { format!("/{s}") };
    let mut out = String::from("file://");
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b':' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn path_of(u: &str) -> PathBuf {
    let s = u.trim_start_matches("file://");
    let mut bytes = vec![];
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(x) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                bytes.push(x);
                i += 3;
                continue;
            }
        }
        bytes.push(b[i]);
        i += 1;
    }
    let p = String::from_utf8_lossy(&bytes).to_string();
    // file:///C:/x on Windows
    if p.len() > 2 && p.as_bytes()[2] == b':' {
        PathBuf::from(&p[1..])
    } else {
        PathBuf::from(p)
    }
}

impl Server {
    async fn send(&mut self, msg: &Value) -> Result<()> {
        let body = msg.to_string();
        self.stdin.write_all(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn read(&mut self) -> Result<Value> {
        let mut len = 0usize;
        loop {
            let mut line = String::new();
            if self.out.read_line(&mut line).await? == 0 {
                bail!("the language server stopped");
            }
            let l = line.trim();
            if l.is_empty() {
                break;
            }
            if let Some(n) = l.strip_prefix("Content-Length:") {
                len = n.trim().parse()?;
            }
        }
        let mut buf = vec![0; len];
        self.out.read_exact(&mut buf).await?;
        Ok(serde_json::from_slice(&buf)?)
    }

    /// Send a request and wait for its answer, answering the server's own
    /// requests (configuration, progress) on the way so it doesn't stall.
    async fn request(&mut self, method: &str, params: Value, secs: u64) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await?;
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("the language server didn't answer in {secs}s");
            }
            let m = tokio::time::timeout(left, self.read()).await.map_err(|_| anyhow!("the language server didn't answer in {secs}s"))??;
            if m["id"] == json!(id) && m.get("method").is_none() {
                if let Some(e) = m.get("error") {
                    bail!("{}", e["message"].as_str().unwrap_or("the language server returned an error"));
                }
                return Ok(m["result"].clone());
            }
            if let (Some(mid), Some(method)) = (m.get("id"), m["method"].as_str()) {
                let result = match method {
                    "workspace/configuration" => json!(m["params"]["items"].as_array().map(|a| vec![Value::Null; a.len()]).unwrap_or_default()),
                    _ => Value::Null,
                };
                self.send(&json!({"jsonrpc": "2.0", "id": mid, "result": result})).await?;
            }
        }
    }

    async fn open(&mut self, path: &Path) -> Result<()> {
        let text = std::fs::read_to_string(path)?;
        let u = uri(path);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        match self.opened.get(&u).copied() {
            None => {
                self.opened.insert(u.clone(), 1);
                self.send(&json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {"textDocument": {"uri": u, "languageId": language_id(ext), "version": 1, "text": text}}})).await
            }
            Some(v) => {
                // Agents edit files between lookups: send the current text.
                self.opened.insert(u.clone(), v + 1);
                self.send(&json!({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {"textDocument": {"uri": u, "version": v + 1}, "contentChanges": [{"text": text}]}})).await
            }
        }
    }
}

async fn start(root: &Path, argv: &[String]) -> Result<Server> {
    let mut cmd = tokio::process::Command::new(&argv[0]);
    crate::proc::no_window(&mut cmd);
    cmd.args(&argv[1..]).current_dir(root).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
    let out = BufReader::new(child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?);
    let mut s = Server { child, stdin, out, next_id: 0, opened: HashMap::new(), started: Instant::now(), root: root.to_path_buf() };
    let ru = uri(root);
    s.request(
        "initialize",
        json!({
            "processId": std::process::id(), "rootUri": ru, "workspaceFolders": [{"uri": ru, "name": "project"}],
            "capabilities": {"textDocument": {"definition": {}, "references": {}, "hover": {"contentFormat": ["plaintext", "markdown"]}, "typeDefinition": {}, "implementation": {}}, "workspace": {"configuration": true, "workspaceFolders": true}},
        }),
        60,
    )
    .await?;
    s.send(&json!({"jsonrpc": "2.0", "method": "initialized", "params": {}})).await?;
    Ok(s)
}

async fn server(root: &Path, lang: &'static str, argv: &[String]) -> Result<Arc<Mutex<Server>>> {
    let k = (root.to_path_buf(), lang);
    let existing = pool().lock().unwrap().get(&k).cloned();
    if let Some(s) = existing {
        let alive = s.lock().await.child.try_wait().map(|x| x.is_none()).unwrap_or(false);
        if alive {
            return Ok(s);
        }
    }
    let s = Arc::new(Mutex::new(start(root, argv).await?));
    pool().lock().unwrap().insert(k, s.clone());
    Ok(s)
}

/// Line (0-based) and column of `symbol` in the file: on `line` if given,
/// else its first whole-word use, preferring a line that defines it.
pub fn position(text: &str, symbol: &str, line: Option<usize>) -> Option<(usize, usize)> {
    let re = regex::Regex::new(&format!(r"\b{}\b", regex::escape(symbol))).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    let utf16 = |l: &str, byte: usize| l[..byte].encode_utf16().count();
    if let Some(n) = line.filter(|n| *n >= 1 && *n <= lines.len()) {
        // Near the given line, since models are often off by a few.
        for d in 0..=3usize {
            for cand in [n - 1 + d, (n - 1).saturating_sub(d)] {
                if let Some(m) = lines.get(cand).and_then(|l| re.find(l)) {
                    return Some((cand, utf16(lines[cand], m.start())));
                }
            }
        }
    }
    let def = regex::Regex::new(r"\b(fn|def|class|struct|enum|trait|type|interface|function|func|const|let|var|impl)\b").ok()?;
    let mut first = None;
    for (i, l) in lines.iter().enumerate() {
        if let Some(m) = re.find(l) {
            if def.is_match(&l[..m.start()]) {
                return Some((i, utf16(l, m.start())));
            }
            first.get_or_insert((i, utf16(l, m.start())));
        }
    }
    first
}

fn locations(v: &Value) -> Vec<(PathBuf, usize)> {
    let items: Vec<Value> = match v {
        Value::Array(a) => a.clone(),
        Value::Null => vec![],
        o => vec![o.clone()],
    };
    items
        .iter()
        .filter_map(|l| {
            let u = l["uri"].as_str().or_else(|| l["targetUri"].as_str())?;
            let r = if l["range"].is_object() { &l["range"] } else { &l["targetSelectionRange"] };
            Some((path_of(u), r["start"]["line"].as_u64()? as usize))
        })
        .collect()
}

fn show(root: &Path, locs: &[(PathBuf, usize)], max: usize) -> String {
    let mut out = String::new();
    let mut files: HashMap<PathBuf, Vec<String>> = HashMap::new();
    for (p, line) in locs.iter().take(max) {
        let lines = files.entry(p.clone()).or_insert_with(|| std::fs::read_to_string(p).unwrap_or_default().lines().map(String::from).collect());
        let rel = p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/");
        out += &format!("{rel}:{}: {}\n", line + 1, lines.get(*line).map(|l| l.trim()).unwrap_or(""));
    }
    if locs.len() > max {
        out += &format!("…and {} more\n", locs.len() - max);
    }
    out
}

/// The `lookup` tool. `what` is definition, references, type or implementations.
pub async fn lookup(root: &Path, file: &str, symbol: &str, line: Option<usize>, what: &str) -> Result<String> {
    let Some((lang, argv)) = server_for(file) else { bail!("no language server") };
    let path = root.join(file);
    let text = std::fs::read_to_string(&path).map_err(|_| anyhow!("{file} doesn't exist"))?;
    let (l, c) = position(&text, symbol, line).ok_or_else(|| anyhow!("{symbol} doesn't appear in {file}"))?;
    let srv = server(root, lang, &argv).await?;
    let mut s = srv.lock().await;
    s.open(&path).await?;
    let pos = json!({"textDocument": {"uri": uri(&path)}, "position": {"line": l, "character": c}});
    let (method, params) = match what {
        "references" => ("textDocument/references", {
            let mut p = pos.clone();
            p["context"] = json!({"includeDeclaration": false});
            p
        }),
        "type" => ("textDocument/hover", pos.clone()),
        "implementations" => ("textDocument/implementation", pos.clone()),
        _ => ("textDocument/definition", pos.clone()),
    };
    // A server that just started may still be indexing: ask again for a while.
    let mut result = Value::Null;
    for _ in 0..15 {
        result = s.request(method, params.clone(), 30).await?;
        let empty = result.is_null() || result.as_array().map(|a| a.is_empty()).unwrap_or(false);
        if !empty || s.started.elapsed() > Duration::from_secs(45) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let root = s.root.clone();
    drop(s);
    if what == "type" {
        let c = &result["contents"];
        let text = c["value"].as_str().map(String::from).or_else(|| c.as_str().map(String::from)).or_else(|| c.as_array().map(|a| a.iter().filter_map(|x| x["value"].as_str().or(x.as_str())).collect::<Vec<_>>().join("\n"))).unwrap_or_default();
        return Ok(if text.trim().is_empty() { format!("The {lang} server has nothing on {symbol} there.") } else { text });
    }
    let locs = locations(&result);
    if locs.is_empty() {
        return Ok(format!("The {lang} server found no {what} for {symbol}."));
    }
    let label = match what {
        "references" => format!("{} place(s) use {symbol}", locs.len()),
        "implementations" => format!("Implementations of {symbol}"),
        _ => format!("{symbol} is defined at"),
    };
    Ok(format!("{label} (from the {lang} language server):\n{}", show(&root, &locs, 40)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_positions_and_round_trips_uris() {
        let src = "import x\n\ndef save(a):\n    return a\n\nsave(1)\n";
        assert_eq!(position(src, "save", None), Some((2, 4)));
        assert_eq!(position(src, "save", Some(6)), Some((5, 0)));
        assert_eq!(position(src, "save", Some(5)), Some((5, 0)), "off by one still lands");
        assert_eq!(position(src, "nope", None), None);
        let p = Path::new("/tmp/my project/a.py");
        assert_eq!(path_of(&uri(p)), p);
    }
}
