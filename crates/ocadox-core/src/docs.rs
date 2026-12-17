//! Docs for the exact versions your project uses, without the internet.
//!
//! Small models make up library APIs. The real ones are already on your disk,
//! at the versions your lock files pin:
//!
//!   Rust    Cargo.lock        → ~/.cargo/registry/src/*/<crate>-<version>/
//!   Node    package-lock.json → node_modules/<pkg>/ (README and .d.ts types)
//!   Python  .venv / venv      → site-packages/<pkg>/ (from *.dist-info)
//!   PHP     composer.lock     → vendor/<vendor>/<pkg>/
//!   Go      go.mod            → $GOMODCACHE/<module>@<version>/
//!
//! Each package's README sections and public signatures (with the doc
//! comments above them) are indexed once per version into `.ocadox/docs/`, and
//! models search them with the `docs` tool.

use crate::search::{bm25, Chunk};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const MAX_FILES: usize = 600;
const MAX_FILE_BYTES: u64 = 300_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Package {
    pub eco: String,
    pub name: String,
    pub version: String,
    pub path: String,
    /// Listed in your own manifest (not only pulled in by something else).
    pub direct: bool,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default())
}

fn cargo_src_dirs() -> Vec<PathBuf> {
    let base = std::env::var("CARGO_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".cargo")).join("registry").join("src");
    std::fs::read_dir(base).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// Names in the project's own manifest, for marking direct dependencies.
fn direct_names(ws: &Path) -> Vec<String> {
    let mut out = vec![];
    let toml = read(&ws.join("Cargo.toml"));
    let mut in_deps = false;
    for l in toml.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            in_deps = t.contains("dependencies");
            continue;
        }
        if in_deps {
            if let Some((k, _)) = t.split_once('=') {
                out.push(k.trim().trim_matches('"').to_string());
            }
        }
    }
    if let Ok(j) = serde_json::from_str::<Value>(&read(&ws.join("package.json"))) {
        for k in ["dependencies", "devDependencies"] {
            out.extend(j[k].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default());
        }
    }
    if let Ok(j) = serde_json::from_str::<Value>(&read(&ws.join("composer.json"))) {
        out.extend(j["require"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default());
    }
    for f in ["requirements.txt", "pyproject.toml"] {
        for l in read(&ws.join(f)).lines() {
            let n: String = l.trim().trim_start_matches('"').chars().take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == '.').collect();
            if !n.is_empty() {
                out.push(n.to_lowercase().replace('_', "-"));
            }
        }
    }
    for l in read(&ws.join("go.mod")).lines() {
        let t = l.trim().trim_start_matches("require").trim();
        if let Some(m) = t.split_whitespace().next() {
            if m.contains('/') {
                out.push(m.to_string());
            }
        }
    }
    out
}

/// Packages your lock files pin whose source is on disk.
pub fn packages(ws: &str) -> Vec<Package> {
    let ws = Path::new(ws);
    let direct = direct_names(ws);
    let is_direct = |n: &str| direct.iter().any(|d| d.eq_ignore_ascii_case(n) || d.replace('_', "-").eq_ignore_ascii_case(&n.replace('_', "-")));
    let mut out = vec![];

    // Rust
    let lock = read(&ws.join("Cargo.lock"));
    if !lock.is_empty() {
        let srcs = cargo_src_dirs();
        for block in lock.split("[[package]]").skip(1) {
            let field = |k: &str| block.lines().find_map(|l| l.trim().strip_prefix(&format!("{k} = ")).map(|v| v.trim_matches('"').to_string()));
            let (Some(name), Some(version)) = (field("name"), field("version")) else { continue };
            if field("source").is_none() {
                continue; // a crate in this workspace
            }
            if let Some(p) = srcs.iter().map(|s| s.join(format!("{name}-{version}"))).find(|p| p.is_dir()) {
                out.push(Package { eco: "rust".into(), direct: is_direct(&name), name, version, path: p.to_string_lossy().into() });
            }
        }
    }
    // Node: top-level node_modules entries from the lock file.
    if let Ok(j) = serde_json::from_str::<Value>(&read(&ws.join("package-lock.json"))) {
        for (k, v) in j["packages"].as_object().into_iter().flatten() {
            let Some(name) = k.strip_prefix("node_modules/").filter(|n| !n.contains("/node_modules/")) else { continue };
            let p = ws.join("node_modules").join(name);
            if p.is_dir() {
                out.push(Package { eco: "node".into(), name: name.into(), version: v["version"].as_str().unwrap_or("?").into(), path: p.to_string_lossy().into(), direct: is_direct(name) });
            }
        }
    }
    // Python: a project virtualenv.
    for venv in [".venv", "venv", "env"] {
        let lib = ws.join(venv).join("lib");
        let site: Vec<PathBuf> = std::fs::read_dir(&lib).into_iter().flatten().flatten().map(|e| e.path().join("site-packages")).chain([ws.join(venv).join("Lib").join("site-packages")]).filter(|p| p.is_dir()).collect();
        for sp in site {
            for e in std::fs::read_dir(&sp).into_iter().flatten().flatten() {
                let fname = e.file_name().to_string_lossy().to_string();
                let Some(stem) = fname.strip_suffix(".dist-info") else { continue };
                let Some((name, version)) = stem.rsplit_once('-') else { continue };
                let tops = read(&e.path().join("top_level.txt"));
                let top = tops.lines().next().map(String::from).unwrap_or_else(|| name.to_lowercase().replace('-', "_"));
                let p = sp.join(&top);
                let p = if p.is_dir() { p } else { sp.join(format!("{top}.py")) };
                if p.exists() {
                    out.push(Package { eco: "python".into(), name: name.to_string(), version: version.into(), path: p.to_string_lossy().into(), direct: is_direct(name) });
                }
            }
        }
    }
    // PHP
    if let Ok(j) = serde_json::from_str::<Value>(&read(&ws.join("composer.lock"))) {
        for p in j["packages"].as_array().into_iter().flatten().chain(j["packages-dev"].as_array().into_iter().flatten()) {
            let name = p["name"].as_str().unwrap_or("");
            let dir = ws.join("vendor").join(name);
            if !name.is_empty() && dir.is_dir() {
                out.push(Package { eco: "php".into(), name: name.into(), version: p["version"].as_str().unwrap_or("?").into(), path: dir.to_string_lossy().into(), direct: is_direct(name) });
            }
        }
    }
    // Go
    let gomod = read(&ws.join("go.mod"));
    if !gomod.is_empty() {
        let cache = std::env::var("GOMODCACHE").map(PathBuf::from).unwrap_or_else(|_| std::env::var("GOPATH").map(PathBuf::from).unwrap_or_else(|_| home().join("go")).join("pkg").join("mod"));
        for l in gomod.lines() {
            let t = l.trim().trim_start_matches("require").trim();
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.len() >= 2 && parts[0].contains('/') && parts[1].starts_with('v') {
                // Module paths store capitals as !lowercase.
                let esc: String = parts[0].chars().flat_map(|c| if c.is_uppercase() { vec!['!', c.to_ascii_lowercase()] } else { vec![c] }).collect();
                let dir = cache.join(format!("{esc}@{}", parts[1]));
                if dir.is_dir() {
                    out.push(Package { eco: "go".into(), name: parts[0].into(), version: parts[1].into(), path: dir.to_string_lossy().into(), direct: is_direct(parts[0]) });
                }
            }
        }
    }
    out.sort_by(|a, b| b.direct.cmp(&a.direct).then(a.name.cmp(&b.name)));
    out
}

fn source_exts(eco: &str) -> &'static [&'static str] {
    match eco {
        "rust" => &["rs"],
        "node" => &["d.ts"],
        "python" => &["py", "pyi"],
        "php" => &["php"],
        "go" => &["go"],
        _ => &[],
    }
}

fn walk(dir: &Path, exts: &[&str], out: &mut Vec<PathBuf>) {
    if out.len() >= MAX_FILES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let n = e.file_name().to_string_lossy().to_lowercase();
        if p.is_dir() {
            if !matches!(n.as_str(), "test" | "tests" | "examples" | "benches" | "node_modules" | "__pycache__" | "testdata" | "fixtures" | ".git" | "target") {
                walk(&p, exts, out);
            }
        } else if exts.iter().any(|x| n.ends_with(&format!(".{x}"))) && !n.ends_with("_test.go") && std::fs::metadata(&p).map(|m| m.len() <= MAX_FILE_BYTES).unwrap_or(false) {
            out.push(p);
        }
        if out.len() >= MAX_FILES {
            return;
        }
    }
}

/// Doc comment lines just above `line` (1-based), plus the signature.
fn with_docs(src: &str, line: usize) -> String {
    let lines: Vec<&str> = src.lines().collect();
    let i = line.saturating_sub(1);
    let mut start = i;
    while start > 0 {
        let t = lines[start - 1].trim();
        if t.starts_with("///") || t.starts_with("//!") || t.starts_with("//") || t.starts_with('*') || t.starts_with("/**") || (t.starts_with('#') && !t.starts_with("#[")) || t.starts_with("#[doc") {
            start -= 1;
        } else {
            break;
        }
        if i - start > 12 {
            break;
        }
    }
    let end = (i + 1).min(lines.len());
    let mut s = lines[start..end].join("\n");
    // Python puts docs under the def.
    if lines.get(i).map(|l| l.trim_start().starts_with("def ") || l.trim_start().starts_with("class ")).unwrap_or(false) {
        if let Some(next) = lines.get(i + 1) {
            if next.trim_start().starts_with("\"\"\"") || next.trim_start().starts_with("'''") {
                s.push('\n');
                s.push_str(&lines[i + 1..(i + 6).min(lines.len())].join("\n"));
            }
        }
    }
    s
}

/// Index one package: README sections and public signatures.
pub fn index_package(p: &Package) -> Vec<Chunk> {
    let root = Path::new(&p.path);
    let label = format!("{} {}", p.name, p.version);
    let mut out = vec![];
    let readme_dir = if root.is_file() { root.parent().unwrap_or(root) } else { root };
    if let Some(r) = std::fs::read_dir(readme_dir).into_iter().flatten().flatten().find(|e| e.file_name().to_string_lossy().to_lowercase().starts_with("readme")) {
        let text = read(&r.path());
        let mut cur = String::new();
        let mut start = 1;
        for (i, l) in text.lines().enumerate() {
            if l.starts_with('#') && !cur.trim().is_empty() {
                out.push(Chunk { path: format!("{label} README"), start, end: i, text: format!("{label} README\n{}", cur.chars().take(1500).collect::<String>()) });
                cur.clear();
                start = i + 1;
            }
            cur.push_str(l);
            cur.push('\n');
        }
        if !cur.trim().is_empty() {
            out.push(Chunk { path: format!("{label} README"), start, end: text.lines().count(), text: format!("{label} README\n{}", cur.chars().take(1500).collect::<String>()) });
        }
    }
    let mut files = vec![];
    if root.is_file() {
        files.push(root.to_path_buf());
    } else {
        walk(root, source_exts(&p.eco), &mut files);
    }
    for f in files {
        let src = read(&f);
        let rel = f.strip_prefix(readme_dir).unwrap_or(&f).to_string_lossy().replace('\\', "/");
        let syms = crate::symbols::parse(&rel, &src);
        for d in syms.defs.iter().take(80) {
            let sig = d.sig.trim();
            // Public surface only, where the language marks it.
            let public = match p.eco.as_str() {
                "rust" => sig.starts_with("pub "),
                "python" => !d.name.starts_with('_') || d.name == "__init__",
                "go" => d.name.chars().next().map(|c| c.is_uppercase()).unwrap_or(false),
                "php" => !sig.contains("private ") && !sig.contains("protected "),
                _ => true,
            };
            if !public {
                continue;
            }
            out.push(Chunk { path: format!("{label} {rel}"), start: d.line, end: d.line, text: format!("{label} {rel}\n{}", with_docs(&src, d.line)) });
        }
    }
    out
}

fn cache_path(state: &Path, p: &Package) -> PathBuf {
    let safe: String = format!("{}-{}-{}", p.eco, p.name, p.version).chars().map(|c| if c.is_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    state.join("docs").join(format!("{safe}.json"))
}

#[derive(Serialize, Deserialize)]
struct Cached {
    chunks: Vec<(String, usize, usize, String)>,
}

/// A package's chunks, from the cache or freshly indexed.
pub fn chunks_for(state: &Path, p: &Package) -> Vec<Chunk> {
    let cp = cache_path(state, p);
    if let Some(c) = std::fs::read_to_string(&cp).ok().and_then(|t| serde_json::from_str::<Cached>(&t).ok()) {
        return c.chunks.into_iter().map(|(path, start, end, text)| Chunk { path, start, end, text }).collect();
    }
    let ch = index_package(p);
    let _ = std::fs::create_dir_all(cp.parent().unwrap());
    let c = Cached { chunks: ch.iter().map(|c| (c.path.clone(), c.start, c.end, c.text.clone())).collect() };
    let _ = std::fs::write(&cp, serde_json::to_string(&c).unwrap_or_default());
    ch
}

/// Search the docs. With `package`, only that package; otherwise your direct
/// dependencies plus any package the query names.
pub fn search(ws: &str, state: &Path, package: &str, query: &str) -> String {
    let all = packages(ws);
    if all.is_empty() {
        return "No installed packages found for this project (Cargo.lock, package-lock.json + node_modules, a .venv, composer.lock + vendor, or go.mod).".into();
    }
    let q = query.to_lowercase();
    let chosen: Vec<&Package> = if !package.trim().is_empty() {
        let p = package.trim().to_lowercase();
        let hit: Vec<&Package> = all.iter().filter(|x| x.name.to_lowercase() == p).collect();
        if hit.is_empty() {
            let close: Vec<&str> = all.iter().filter(|x| x.name.to_lowercase().contains(&p)).map(|x| x.name.as_str()).take(8).collect();
            return format!("No installed package named {package}.{}", if close.is_empty() { String::new() } else { format!(" Did you mean: {}?", close.join(", ")) });
        }
        hit
    } else {
        let named: Vec<&Package> = all.iter().filter(|x| q.contains(&x.name.to_lowercase())).collect();
        if named.is_empty() { all.iter().filter(|x| x.direct).take(30).collect() } else { named }
    };
    let mut pool = vec![];
    for p in &chosen {
        pool.extend(chunks_for(state, p));
    }
    if pool.is_empty() {
        return "Those packages have no README or public signatures Ocadox could read.".into();
    }
    let scores = bm25(&pool, query);
    let mut order: Vec<usize> = (0..pool.len()).filter(|i| scores[*i] > 0.0).collect();
    order.sort_by(|a, b| scores[*b].partial_cmp(&scores[*a]).unwrap_or(std::cmp::Ordering::Equal));
    if order.is_empty() {
        return format!("Nothing in {} matched. Try the exact function or type name.", chosen.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "));
    }
    let mut out = String::new();
    for i in order.into_iter().take(8) {
        let c = &pool[i];
        let body: String = c.text.lines().skip(1).take(14).collect::<Vec<_>>().join("\n");
        out.push_str(&format!("{}:{}\n{body}\n\n", c.path, c.start));
    }
    out
}

pub fn status(ws: &str) -> Value {
    let all = packages(ws);
    let mut by: std::collections::BTreeMap<String, usize> = Default::default();
    for p in &all {
        *by.entry(p.eco.clone()).or_insert(0) += 1;
    }
    json!({"packages": all.len(), "direct": all.iter().filter(|p| p.direct).count(), "by_ecosystem": by})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_lockfile_and_search() {
        // This repository's own Cargo.lock, against the real cargo registry.
        let ws = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let pk = packages(ws.to_str().unwrap());
        if pk.is_empty() {
            eprintln!("skipping: no cargo registry sources here");
            return;
        }
        let serde = pk.iter().find(|p| p.name == "serde_json").expect("serde_json is locked and on disk");
        assert!(!serde.version.is_empty());
        let state = std::env::temp_dir().join(format!("ocadox-docs-{}", rand::random::<u32>()));
        let out = search(ws.to_str().unwrap(), &state, "serde_json", "from_str parse a string into a value");
        assert!(out.contains("serde_json") && out.contains("from_str"), "{out}");
        let _ = std::fs::remove_dir_all(state);
    }
}
