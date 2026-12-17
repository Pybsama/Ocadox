//! The repo map, built from real parsers.
//!
//! Tree-sitter parses Rust, Python, JavaScript, TypeScript/TSX, Go, Java, PHP,
//! C and C++ with each grammar's own tags query, which marks definitions
//! (functions, classes, methods, types) and references (calls, type uses).
//! Other languages fall back to regular expressions.
//!
//! Files are ranked with PageRank over "file A uses something file B
//! defines", tilted toward the files and names the current task mentions, so
//! the map a small model sees starts with the code that matters for this task,
//! the way Aider's repo map does. Parsed files are cached by content hash in
//! `.ocadox/index/symbols.json`, so only changed files are parsed again.

use crate::tools::{project_files, rel_of};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator};

const MAX_FILE: u64 = 400_000;
/// Names defined in more files than this are too generic to link files (new, main, get).
const MAX_DEF_FILES: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Def {
    pub name: String,
    pub kind: String,
    pub line: usize,
    pub sig: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSyms {
    pub path: String,
    pub hash: u64,
    pub defs: Vec<Def>,
    pub refs: Vec<String>,
    pub parser: String,
}

pub struct Index {
    pub files: Vec<FileSyms>,
}

struct Lang {
    language: Language,
    query: Query,
}

fn langs() -> &'static HashMap<&'static str, Option<Lang>> {
    static L: OnceLock<HashMap<&'static str, Option<Lang>>> = OnceLock::new();
    L.get_or_init(|| {
        let mk = |language: Language, q: &str| Query::new(&language, q).ok().map(|query| Lang { language, query });
        let ts_query = format!("{}\n{}", tree_sitter_javascript::TAGS_QUERY, tree_sitter_typescript::TAGS_QUERY);
        let mut m = HashMap::new();
        m.insert("rs", mk(tree_sitter_rust::LANGUAGE.into(), tree_sitter_rust::TAGS_QUERY));
        m.insert("py", mk(tree_sitter_python::LANGUAGE.into(), tree_sitter_python::TAGS_QUERY));
        m.insert("js", mk(tree_sitter_javascript::LANGUAGE.into(), tree_sitter_javascript::TAGS_QUERY));
        m.insert("ts", mk(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(), &ts_query).or_else(|| mk(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(), tree_sitter_typescript::TAGS_QUERY)));
        m.insert("tsx", mk(tree_sitter_typescript::LANGUAGE_TSX.into(), &ts_query).or_else(|| mk(tree_sitter_typescript::LANGUAGE_TSX.into(), tree_sitter_typescript::TAGS_QUERY)));
        m.insert("go", mk(tree_sitter_go::LANGUAGE.into(), tree_sitter_go::TAGS_QUERY));
        m.insert("java", mk(tree_sitter_java::LANGUAGE.into(), tree_sitter_java::TAGS_QUERY));
        m.insert("php", mk(tree_sitter_php::LANGUAGE_PHP.into(), tree_sitter_php::TAGS_QUERY));
        m.insert("c", mk(tree_sitter_c::LANGUAGE.into(), tree_sitter_c::TAGS_QUERY));
        m.insert("cpp", mk(tree_sitter_cpp::LANGUAGE.into(), tree_sitter_cpp::TAGS_QUERY));
        m
    })
}

fn lang_key(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "rs" => "rs",
        "py" | "pyi" => "py",
        "js" | "mjs" | "cjs" | "jsx" => "js",
        "ts" | "mts" | "cts" => "ts",
        "tsx" => "tsx",
        "go" => "go",
        "java" => "java",
        "php" => "php",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        _ => return None,
    })
}

/// Which languages get a real parser (for the docs and the UI).
pub fn parsed_languages() -> Vec<&'static str> {
    let mut v: Vec<&str> = langs().iter().filter(|(_, l)| l.is_some()).map(|(k, _)| *k).collect();
    v.sort();
    v
}

pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn sig_of(src: &str, line: usize) -> String {
    let l = src.lines().nth(line.saturating_sub(1)).unwrap_or("").trim();
    let l = l.trim_end_matches('{').trim_end();
    if l.chars().count() > 120 {
        format!("{}…", l.chars().take(119).collect::<String>())
    } else {
        l.to_string()
    }
}

fn parse_ts(lang: &Lang, src: &str) -> Option<(Vec<Def>, Vec<String>)> {
    let mut parser = Parser::new();
    parser.set_language(&lang.language).ok()?;
    let tree = parser.parse(src, None)?;
    let names = lang.query.capture_names();
    let mut defs = vec![];
    let mut refs = HashSet::new();
    let mut cursor = QueryCursor::new();
    let mut it = cursor.matches(&lang.query, tree.root_node(), src.as_bytes());
    while let Some(m) = it.next() {
        let mut name = None;
        let mut role: Option<&str> = None;
        let mut node_line = 0;
        for c in m.captures {
            let cn = names[c.index as usize];
            if cn == "name" {
                name = c.node.utf8_text(src.as_bytes()).ok();
            } else if let Some(r) = cn.strip_prefix("definition.").or_else(|| cn.strip_prefix("reference.").map(|_| "ref")) {
                role = Some(r);
                node_line = c.node.start_position().row + 1;
            }
        }
        let (Some(name), Some(role)) = (name, role) else { continue };
        let name = name.trim_matches(|c: char| c == '"' || c == '\'').to_string();
        if name.is_empty() || name.len() > 80 {
            continue;
        }
        if role == "ref" {
            refs.insert(name);
        } else {
            let line = if node_line == 0 { 1 } else { node_line };
            if !defs.iter().any(|d: &Def| d.name == name && d.line == line) {
                defs.push(Def { sig: sig_of(src, line), name, kind: role.to_string(), line });
            }
        }
    }
    defs.sort_by_key(|d| d.line);
    let mut refs: Vec<String> = refs.into_iter().collect();
    refs.sort();
    Some((defs, refs))
}

fn fallback_patterns() -> &'static Vec<(&'static [&'static str], Regex)> {
    static P: OnceLock<Vec<(&'static [&'static str], Regex)>> = OnceLock::new();
    P.get_or_init(|| {
        let r = |p: &str| Regex::new(p).unwrap();
        vec![
            (&["kt", "cs", "scala", "swift"][..], r(r"(?m)^\s*(?:public|private|protected|internal|static|final|abstract|open|override|data|sealed|\s)*(?:class|interface|enum|record|struct|object|fun|func|def)\s+(\w+)")),
            (&["lua"][..], r(r"(?m)^\s*(?:local\s+)?function\s+([\w\.:]+)")),
            (&["rb"][..], r(r"(?m)^\s*(?:class|module|def)\s+([\w\.]+)")),
            (&["sh", "bash"][..], r(r"(?m)^\s*(?:function\s+)?(\w+)\s*\(\)\s*\{")),
            (&["vue", "svelte", "astro"][..], r(r"(?m)^\s*(?:export\s+)?(?:async\s+)?(?:function|class)\s+(\w+)|^\s*(?:export\s+)?const\s+(\w+)\s*=\s*(?:async\s*)?\(")),
            (&["ex", "exs"][..], r(r"(?m)^\s*(?:def|defp|defmodule)\s+([\w\.]+)")),
            (&["zig"][..], r(r"(?m)^\s*(?:pub\s+)?fn\s+(\w+)")),
        ]
    })
}

fn ident_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\b[A-Za-z_][A-Za-z0-9_]{2,}\b").unwrap())
}

fn parse_fallback(ext: &str, src: &str) -> (Vec<Def>, Vec<String>) {
    let mut defs = vec![];
    if let Some((_, re)) = fallback_patterns().iter().find(|(exts, _)| exts.contains(&ext)) {
        for c in re.captures_iter(src) {
            let m = c.get(2).or_else(|| c.get(1));
            if let Some(m) = m {
                let line = src[..m.start()].matches('\n').count() + 1;
                defs.push(Def { name: m.as_str().to_string(), kind: "symbol".into(), line, sig: sig_of(src, line) });
            }
        }
    }
    let defined: HashSet<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    let mut refs: Vec<String> = ident_re().find_iter(src).map(|m| m.as_str()).filter(|w| !defined.contains(w)).map(String::from).collect::<HashSet<_>>().into_iter().collect();
    refs.sort();
    refs.truncate(400);
    (defs, refs)
}

/// Parse one file's text.
pub fn parse(path: &str, src: &str) -> FileSyms {
    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let hash = fnv(src.as_bytes());
    if let Some(lang) = lang_key(&ext).and_then(|k| langs().get(k)).and_then(|l| l.as_ref()) {
        if let Some((defs, refs)) = parse_ts(lang, src) {
            return FileSyms { path: path.into(), hash, defs, refs, parser: "tree-sitter".into() };
        }
    }
    let (defs, refs) = parse_fallback(&ext, src);
    let parser = if defs.is_empty() { "none" } else { "regex" }.to_string();
    FileSyms { path: path.into(), hash, defs, refs, parser }
}

/// Build (or refresh) the index for the project at `root`, reusing cached
/// results for files whose content hasn't changed.
pub fn index(root: &str, cache_dir: Option<&Path>) -> Index {
    let cache_file = cache_dir.map(|d| d.join("symbols.json"));
    let cached: HashMap<String, FileSyms> = cache_file
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<Vec<FileSyms>>(&t).ok())
        .map(|v| v.into_iter().map(|f| (f.path.clone(), f)).collect())
        .unwrap_or_default();
    let mut files = vec![];
    let mut changed = false;
    for f in project_files(Path::new(root)) {
        let rel = rel_of(root, &f);
        if std::fs::metadata(&f).map(|m| m.len() > MAX_FILE).unwrap_or(true) {
            files.push(FileSyms { path: rel, hash: 0, defs: vec![], refs: vec![], parser: "none".into() });
            continue;
        }
        let Ok(bytes) = std::fs::read(&f) else { continue };
        let Ok(src) = String::from_utf8(bytes) else {
            files.push(FileSyms { path: rel, hash: 0, defs: vec![], refs: vec![], parser: "none".into() });
            continue;
        };
        let h = fnv(src.as_bytes());
        match cached.get(&rel).filter(|c| c.hash == h) {
            Some(c) => files.push(c.clone()),
            None => {
                changed = true;
                files.push(parse(&rel, &src));
            }
        }
    }
    if changed || cached.len() != files.len() {
        if let (Some(p), Some(d)) = (&cache_file, cache_dir) {
            let _ = std::fs::create_dir_all(d);
            if let Ok(t) = serde_json::to_string(&files) {
                let _ = std::fs::write(p, t);
            }
        }
    }
    Index { files }
}

fn words(text: &str) -> HashSet<String> {
    ident_re().find_iter(text).map(|m| m.as_str().to_lowercase()).collect()
}

impl Index {
    /// PageRank over "uses something defined in", tilted toward `focus`
    /// (the task, a step goal, file names).
    pub fn rank(&self, focus: &str) -> Vec<f64> {
        let n = self.files.len();
        if n == 0 {
            return vec![];
        }
        let mut definers: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, f) in self.files.iter().enumerate() {
            for d in &f.defs {
                let v = definers.entry(d.name.as_str()).or_default();
                if !v.contains(&i) {
                    v.push(i);
                }
            }
        }
        // A name every file uses (json, log) says little about how two files relate.
        let mut users: HashMap<&str, usize> = HashMap::new();
        for f in &self.files {
            for r in &f.refs {
                *users.entry(r.as_str()).or_insert(0) += 1;
            }
        }
        let mut out: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); n];
        for (i, f) in self.files.iter().enumerate() {
            for r in &f.refs {
                if let Some(ds) = definers.get(r.as_str()).filter(|d| d.len() <= MAX_DEF_FILES) {
                    let w = 1.0 / (users.get(r.as_str()).copied().unwrap_or(1) as f64).sqrt();
                    for &j in ds {
                        if j != i {
                            *out[i].entry(j).or_insert(0.0) += w;
                        }
                    }
                }
            }
        }
        // Focus: files whose path or definitions the task mentions.
        let fw = words(focus);
        let focus_lc = focus.to_lowercase();
        let mut pers: Vec<f64> = self
            .files
            .iter()
            .map(|f| {
                let mut s = 1.0;
                if focus_lc.contains(&f.path.to_lowercase()) {
                    s += 40.0;
                }
                let stem = Path::new(&f.path).file_stem().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
                if stem.len() > 2 && fw.contains(&stem) {
                    s += 15.0;
                }
                // Module declarations (mod tournament;) aren't the code itself.
                let named = f.defs.iter().filter(|d| d.kind != "module" && fw.contains(&d.name.to_lowercase())).count();
                s += (named as f64 * 2.0).min(6.0);
                s
            })
            .collect();
        let boost = pers.clone();
        let total: f64 = pers.iter().sum();
        pers.iter_mut().for_each(|p| *p /= total);
        let mut rank = pers.clone();
        for _ in 0..25 {
            let mut next: Vec<f64> = pers.iter().map(|p| 0.15 * p).collect();
            let mut dangling = 0.0;
            for (i, edges) in out.iter().enumerate() {
                let w: f64 = edges.values().map(|v| v.sqrt()).sum();
                if w == 0.0 {
                    dangling += rank[i];
                    continue;
                }
                for (&j, &v) in edges {
                    next[j] += 0.85 * rank[i] * v.sqrt() / w;
                }
            }
            for (k, p) in pers.iter().enumerate() {
                next[k] += 0.85 * dangling * p;
            }
            rank = next;
        }
        // Files the task names come first; what they use follows through the links.
        rank.iter().zip(&boost).map(|(r, b)| r * b).collect()
    }

    /// The outline a model sees: highest-ranked files first, with their
    /// definitions' signature lines, within `max_chars`.
    pub fn map(&self, focus: &str, max_chars: usize) -> String {
        let rank = self.rank(focus);
        let mut order: Vec<usize> = (0..self.files.len()).collect();
        order.sort_by(|a, b| rank[*b].partial_cmp(&rank[*a]).unwrap_or(std::cmp::Ordering::Equal).then(self.files[*a].path.cmp(&self.files[*b].path)));
        let mut out = String::new();
        let mut bare = vec![];
        for i in order {
            let f = &self.files[i];
            if f.defs.is_empty() {
                bare.push(f.path.as_str());
                continue;
            }
            let mut block = format!("{}:\n", f.path);
            for d in f.defs.iter().take(16) {
                block.push_str(&format!("  {}│ {}\n", d.line, d.sig));
            }
            if f.defs.len() > 16 {
                block.push_str(&format!("  … {} more\n", f.defs.len() - 16));
            }
            if out.len() + block.len() > max_chars {
                bare.push(f.path.as_str());
                continue;
            }
            out.push_str(&block);
        }
        if !bare.is_empty() {
            let mut tail = String::from("Other files: ");
            let mut shown = 0;
            for p in &bare {
                if out.len() + tail.len() + p.len() + 2 > max_chars {
                    break;
                }
                if shown > 0 {
                    tail.push_str(", ");
                }
                tail.push_str(p);
                shown += 1;
            }
            if shown < bare.len() {
                tail.push_str(&format!("{}…and {} more", if shown > 0 { ", " } else { "" }, bare.len() - shown));
            }
            out.push_str(&tail);
            out.push('\n');
        }
        out
    }

    /// Where `name` is defined: exact matches, else case-insensitive partial ones.
    pub fn find_defs(&self, name: &str) -> Vec<(&FileSyms, &Def)> {
        let exact: Vec<_> = self.files.iter().flat_map(|f| f.defs.iter().filter(|d| d.name == name).map(move |d| (f, d))).collect();
        if !exact.is_empty() {
            return exact;
        }
        let lc = name.to_lowercase();
        self.files.iter().flat_map(|f| f.defs.iter().filter(|d| d.name.to_lowercase().contains(&lc)).map(move |d| (f, d))).take(12).collect()
    }
}

/// Definitions and uses of `name` across the project, as text for a model.
pub fn find_symbol(root: &str, cache_dir: Option<&Path>, name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        return "Give a name to look up.".into();
    }
    let idx = index(root, cache_dir);
    let defs = idx.find_defs(name);
    let mut out = String::new();
    if defs.is_empty() {
        out.push_str(&format!("No definition of {name} found.\n"));
    } else {
        out.push_str("Defined in:\n");
        for (f, d) in &defs {
            out.push_str(&format!("  {}:{} ({}) {}\n", f.path, d.line, d.kind, d.sig));
        }
    }
    let exact = defs.first().map(|(_, d)| d.name.clone()).unwrap_or_else(|| name.to_string());
    let Ok(re) = Regex::new(&format!(r"\b{}\b", regex::escape(&exact))) else { return out };
    let def_lines: HashSet<(String, usize)> = defs.iter().map(|(f, d)| (f.path.clone(), d.line)).collect();
    let mut uses = vec![];
    let mut total = 0;
    for f in project_files(Path::new(root)) {
        if std::fs::metadata(&f).map(|m| m.len() > MAX_FILE).unwrap_or(true) {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(&f) else { continue };
        let rel = rel_of(root, &f);
        for (i, l) in src.lines().enumerate() {
            if re.is_match(l) && !def_lines.contains(&(rel.clone(), i + 1)) {
                total += 1;
                if uses.len() < 30 {
                    uses.push(format!("  {rel}:{}: {}", i + 1, l.trim().chars().take(140).collect::<String>()));
                }
            }
        }
    }
    if uses.is_empty() {
        out.push_str(&format!("No uses of {exact} found.\n"));
    } else {
        out.push_str(&format!("Used {total} time(s){}:\n{}\n", if total > uses.len() { format!(", first {}", uses.len()) } else { String::new() }, uses.join("\n")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsers_find_defs_and_refs() {
        let rs = parse("a.rs", "pub struct Cart { n: u32 }\nimpl Cart {\n    pub fn total(&self) -> u32 { helper(self.n) }\n}\nfn helper(x: u32) -> u32 { x }\n");
        assert_eq!(rs.parser, "tree-sitter");
        let names: Vec<&str> = rs.defs.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&"Cart") && names.contains(&"total") && names.contains(&"helper"), "{names:?}");
        assert!(rs.refs.contains(&"helper".to_string()));

        let py = parse("b.py", "class Shop:\n    def checkout(self):\n        return total_price(self)\n\ndef total_price(s):\n    return 1\n");
        assert_eq!(py.parser, "tree-sitter");
        assert!(py.defs.iter().any(|d| d.name == "checkout" && d.line == 2));
        assert!(py.refs.contains(&"total_price".to_string()));

        let ts = parse("c.ts", "export function login(u: string): boolean { return check(u) }\nclass Api { get() {} }\n");
        assert!(ts.defs.iter().any(|d| d.name == "login"), "{:?}", ts.defs);

        let rb = parse("d.rb", "class Foo\n  def bar\n  end\nend\n");
        assert_eq!(rb.parser, "regex");
        assert!(rb.defs.iter().any(|d| d.name == "bar"));
    }

    #[test]
    fn ranking_follows_uses_and_focus() {
        let idx = Index {
            files: vec![
                parse("src/main.py", "from cart import total\nprint(total())\n"),
                parse("src/cart.py", "def total():\n    return tax()\n"),
                parse("src/tax.py", "def tax():\n    return 1\n"),
                parse("src/unrelated.py", "def lonely():\n    pass\n"),
            ],
        };
        let r = idx.rank("");
        assert!(r[2] > r[3], "tax.py is used, unrelated.py isn't");
        let r = idx.rank("fix the lonely function");
        assert!(r[3] > r[0], "focus lifts the file the task names");
        let m = idx.map("fix the lonely function", 10_000);
        assert!(m.starts_with("src/unrelated.py:"), "{m}");
        assert!(m.contains("1│ def lonely():"));
    }
}
