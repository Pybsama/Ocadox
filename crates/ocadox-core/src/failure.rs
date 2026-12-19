//! Reading a failed check the way a person would.
//!
//! A small model handed 3,000 characters of compiler output often reads the
//! whole file again and loses the error on the way. This pulls out where
//! things broke (file, line, message) for Rust, TypeScript, Python, Go, C/C++
//! and most tools that print `path:line:col`, and shows the lines around each
//! spot, numbered like `read`, so the fixer starts at the right place.
//!
//! It also tells how bad a failure is (the build breaks, or only tests fail),
//! so a fix that makes things worse can be undone, and it keeps a small memory
//! of fixes that worked (`.ocadox/fixes.jsonl`): a new failure that looks like
//! an old one comes with the change that fixed it last time.

use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

/// One place an error points at.
#[derive(Debug, Clone, PartialEq)]
pub struct Loc {
    /// As printed, with forward slashes.
    pub file: String,
    pub line: usize,
    pub msg: String,
}

const CODE_EXT: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "c", "h", "cc", "cpp", "hpp", "cs", "java", "kt", "swift", "rb", "php", "lua", "zig", "vue", "svelte", "dart", "scala", "ex", "exs", "toml", "json", "yaml", "yml", "html", "css", "scss",
];

fn code_file(f: &str) -> bool {
    let ext = f.rsplit('.').next().unwrap_or("").to_lowercase();
    CODE_EXT.contains(&ext.as_str()) && !f.contains("/rustc/") && !f.contains("/.cargo/registry/") && !f.contains("node_modules/")
}

fn clean_path(p: &str) -> String {
    p.trim().trim_matches(|c| c == '"' || c == '\'' || c == '(' || c == ')').replace('\\', "/")
}

/// Where the failure points, in the order printed, without repeats.
pub fn locations(output: &str) -> Vec<Loc> {
    let colon = regex::Regex::new(r"(?m)^\s*(?:-->\s*)?((?:[A-Za-z]:)?[^\s:()<>]+?\.[A-Za-z]{1,6}):(\d+)(?::(\d+))?:?\s*(.*)$").expect("valid regex");
    let arrow = regex::Regex::new(r"^\s*-->\s*((?:[A-Za-z]:)?[^\s]+?\.[A-Za-z]{1,6}):(\d+)(?::\d+)?").expect("valid regex");
    let paren = regex::Regex::new(r"^\s*((?:[A-Za-z]:)?[^\s()]+?\.[A-Za-z]{1,6})\((\d+),\d+\):\s*(.*)$").expect("valid regex");
    let python = regex::Regex::new(r#"^\s*File "([^"]+)", line (\d+)"#).expect("valid regex");
    let mut out: Vec<Loc> = vec![];
    let mut last_msg = String::new();
    let mut py: Vec<Loc> = vec![];
    let lines: Vec<&str> = output.lines().collect();
    for (i, raw) in lines.iter().enumerate() {
        let l = raw.trim_end();
        let t = l.trim_start();
        // Rust / clang style: "error[E0425]: message" then " --> file:line:col".
        if t.starts_with("error") || t.starts_with("warning: unused") {
            if t.starts_with("error") {
                last_msg = t.to_string();
            }
            continue;
        }
        if let Some(c) = arrow.captures(l) {
            let file = clean_path(&c[1]);
            if code_file(&file) && !last_msg.is_empty() {
                out.push(Loc { file, line: c[2].parse().unwrap_or(1), msg: last_msg.clone() });
            }
            continue;
        }
        if let Some(c) = python.captures(l) {
            let file = clean_path(&c[1]);
            if code_file(&file) {
                // The message is at the end of the traceback.
                let msg = lines[i..].iter().map(|x| x.trim()).find(|x| x.contains("Error") || x.contains("Exception")).unwrap_or("").to_string();
                py.push(Loc { file, line: c[2].parse().unwrap_or(1), msg });
            }
            continue;
        }
        if let Some(c) = paren.captures(l) {
            let file = clean_path(&c[1]);
            if code_file(&file) {
                out.push(Loc { file, line: c[2].parse().unwrap_or(1), msg: c[3].trim().to_string() });
            }
            continue;
        }
        if let Some(c) = colon.captures(l) {
            let file = clean_path(&c[1]);
            if !code_file(&file) || file.starts_with("http") {
                continue;
            }
            let rest = c.get(4).map(|m| m.as_str().trim()).unwrap_or("");
            // A plain "file:line" mention (a test's panic location, a stack frame) counts too.
            let msg = if rest.is_empty() { last_msg.clone() } else { rest.to_string() };
            out.push(Loc { file, line: c[2].parse().unwrap_or(1), msg });
        }
    }
    // A Python traceback's last frame inside the project is where it broke.
    if let Some(l) = py.iter().rev().find(|l| !l.file.contains("site-packages") && !l.file.contains("/lib/python")) {
        out.insert(0, l.clone());
    }
    let mut seen = HashSet::new();
    out.retain(|l| seen.insert((l.file.clone(), l.line)));
    out
}

/// A printed path as a file inside `root`, when it is one: relative paths
/// directly, absolute ones (or ones from another machine) by their longest
/// tail that exists here.
pub fn resolve_in(root: &str, file: &str) -> Option<String> {
    let parts: Vec<&str> = file.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    for i in 0..parts.len() {
        let rel = parts[i..].join("/");
        if rel.contains(':') {
            continue;
        }
        if Path::new(root).join(&rel).is_file() {
            return Some(rel);
        }
    }
    None
}

/// How bad a failure is: 2 when the build or the code itself is broken
/// (nothing ran), 1 when it builds but checks fail, 0 when nothing failed.
pub fn severity(output: &str) -> u8 {
    if output.trim().is_empty() {
        return 0;
    }
    let o = output;
    const BROKEN: &[&str] = &[
        "could not compile",
        "error[E",
        "error: expected",
        "error: unexpected",
        "error: mismatched",
        "error: unterminated",
        "SyntaxError",
        "IndentationError",
        "ModuleNotFoundError",
        "ImportError",
        "error TS",
        "[build failed]",
        "build failed",
        "Build failed",
        "compilation terminated",
        "Compilation failed",
        "cannot find symbol",
        "Parse error",
        "ParseError",
        "undefined reference to",
    ];
    if BROKEN.iter().any(|b| o.contains(b)) {
        2
    } else {
        1
    }
}

/// The line the failure points at in `rel` (a project-relative path), if any.
pub fn line_in(root: &str, output: &str, rel: &str) -> Option<usize> {
    let want = rel.trim_start_matches("./").replace('\\', "/");
    locations(output).into_iter().find(|l| resolve_in(root, &l.file).is_some_and(|r| r == want)).map(|l| l.line)
}

/// Each spot the failure points at, with the lines around it numbered like
/// `read` and the failing line marked. Empty when nothing points inside the project.
pub fn brief(root: &str, output: &str) -> String {
    let mut parts = vec![];
    for l in locations(output) {
        let Some(rel) = resolve_in(root, &l.file) else { continue };
        let Ok(text) = std::fs::read_to_string(Path::new(root).join(&rel)) else { continue };
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() {
            continue;
        }
        let at = l.line.clamp(1, lines.len());
        let (a, b) = (at.saturating_sub(10).max(1), (at + 10).min(lines.len()));
        let mut s = format!("{rel}:{at}: {}\n", l.msg.chars().take(300).collect::<String>());
        for n in a..=b {
            let line: String = lines[n - 1].chars().take(300).collect();
            s.push_str(&format!("{}{n}: {line}\n", if n == at { ">" } else { " " }));
        }
        parts.push(s);
        if parts.len() >= 4 {
            break;
        }
    }
    if parts.is_empty() {
        return String::new();
    }
    format!("Where it fails (\">\" marks the line):\n\n{}", parts.join("\n"))
}

/// The words that identify a kind of failure, with paths, numbers and names in
/// backticks taken out, so the same mistake in another file still matches.
pub fn signature(output: &str) -> HashSet<String> {
    let strip = regex::Regex::new(r"`[^`]*`|'[^']*'|\x22[^\x22]*\x22|[\w./\\:-]+\.[A-Za-z]{1,6}(:\d+)*|0x[0-9a-fA-F]+|\d+").expect("valid regex");
    let codes = regex::Regex::new(r"\b(E\d{4}|TS\d{4})\b").expect("valid regex");
    let mut words = HashSet::new();
    for l in output.lines() {
        let t = l.trim();
        let is_err = t.starts_with("error") || t.contains("Error") || t.contains("panicked") || t.contains("FAILED") || t.contains("assert") || t.contains("expected");
        if !is_err {
            continue;
        }
        // Error codes (E0425, TS2304) are the strongest hint; keep them whole.
        for code in codes.find_iter(t) {
            words.insert(code.as_str().to_string());
        }
        let cleaned = strip.replace_all(t, " ").to_lowercase();
        for w in cleaned.split(|c: char| !c.is_alphanumeric() && c != '_') {
            if w.len() > 2 && !["error", "the", "and", "for", "with", "this", "that", "not", "was", "are"].contains(&w) {
                words.insert(w.to_string());
            }
        }
    }
    words
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    a.intersection(b).count() as f64 / a.union(b).count() as f64
}

const MEMORY: &str = "fixes.jsonl";
const KEEP: usize = 300;

/// Remember a failure and the change that fixed it.
pub fn remember(state_dir: &Path, failure: &str, diff: &str) {
    let sig = signature(failure);
    if sig.len() < 2 || diff.trim().is_empty() {
        return;
    }
    let head: String = failure.lines().filter(|l| l.trim_start().starts_with("error") || l.contains("Error") || l.contains("panicked")).take(4).collect::<Vec<_>>().join("\n");
    let rec = json!({"sig": sig.into_iter().collect::<Vec<_>>(), "failure": head.chars().take(600).collect::<String>(), "diff": diff.chars().take(4000).collect::<String>(), "at": crate::now_secs()});
    let p = state_dir.join(MEMORY);
    let mut lines: Vec<String> = std::fs::read_to_string(&p).unwrap_or_default().lines().map(String::from).collect();
    lines.push(rec.to_string());
    if lines.len() > KEEP {
        lines.drain(..lines.len() - KEEP);
    }
    let _ = std::fs::create_dir_all(state_dir);
    let _ = std::fs::write(&p, lines.join("\n") + "\n");
}

/// Past fixes for failures like this one, most alike first: (likeness 0-1, failure, diff).
pub fn similar(state_dir: &Path, failure: &str, k: usize) -> Vec<(f64, String, String)> {
    let sig = signature(failure);
    let text = std::fs::read_to_string(state_dir.join(MEMORY)).unwrap_or_default();
    let mut hits: Vec<(f64, String, String)> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|v| {
            let s: HashSet<String> = v["sig"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
            (jaccard(&sig, &s), v["failure"].as_str().unwrap_or("").to_string(), v["diff"].as_str().unwrap_or("").to_string())
        })
        .filter(|h| h.0 >= 0.35)
        .collect();
    hits.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    // The same fix remembered twice shows once.
    let mut seen = HashSet::new();
    hits.retain(|h| seen.insert(h.2.clone()));
    hits.truncate(k);
    hits
}

/// The text a fixer gets about past fixes, or nothing.
pub fn past_fixes(state_dir: &Path, failure: &str) -> String {
    let hits = similar(state_dir, failure, 2);
    if hits.is_empty() {
        return String::new();
    }
    let mut s = String::from("A failure like this was fixed before in this project. What failed then, and the change that fixed it:\n");
    for (_, f, d) in hits {
        let d: String = d.lines().take(60).collect::<Vec<_>>().join("\n");
        s.push_str(&format!("\n{f}\n```diff\n{d}\n```\n"));
    }
    s
}

/// The project's main language, from its files: "rust", "python"... None for
/// an empty project or one that's mostly not code.
pub fn main_language(root: &str) -> Option<String> {
    let mut count: std::collections::BTreeMap<&str, usize> = Default::default();
    for f in crate::tools::project_files(Path::new(root)).iter().take(20_000) {
        let lang = match f.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
            "rs" => "rust",
            "py" => "python",
            "ts" | "tsx" => "typescript",
            "js" | "jsx" | "mjs" | "cjs" => "javascript",
            "go" => "go",
            "java" | "kt" => "jvm",
            "c" | "h" | "cc" | "cpp" | "hpp" => "c++",
            "cs" => "csharp",
            "php" => "php",
            "rb" => "ruby",
            "swift" => "swift",
            "lua" => "lua",
            "gd" => "gdscript",
            _ => continue,
        };
        *count.entry(lang).or_default() += 1;
    }
    count.into_iter().max_by_key(|(_, n)| *n).filter(|(_, n)| *n >= 2).map(|(l, _)| l.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ocadox-failure-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const RUST: &str = "   Compiling ocadox-core v0.4.7 (D:\\Documents\\Ocadox\\crates\\ocadox-core)\nerror: expected `;`, found `}`\n   --> crates\\ocadox-core\\tests\\engine.rs:764:138\n    |\n764 |  let r = http().get(x).send().await.is_err()\n    |                                              ^ help: add `;` here\nwarning: unused variable: `r`\n   --> crates\\ocadox-core\\tests\\engine.rs:764:13\nerror: could not compile `ocadox-core` (test \"engine\") due to 1 previous error; 1 warning emitted";

    #[test]
    fn finds_rust_errors_and_skips_warnings() {
        let l = locations(RUST);
        assert_eq!(l.len(), 1, "{l:?}");
        assert_eq!(l[0].file, "crates/ocadox-core/tests/engine.rs");
        assert_eq!(l[0].line, 764);
        assert!(l[0].msg.contains("expected `;`"));
        assert_eq!(severity(RUST), 2);
    }

    #[test]
    fn finds_other_languages() {
        let ts = locations("src/app.ts(12,5): error TS2304: Cannot find name 'foo'.");
        assert_eq!((ts[0].file.as_str(), ts[0].line), ("src/app.ts", 12));
        let gcc = locations("main.c:3:9: error: 'x' undeclared");
        assert_eq!((gcc[0].file.as_str(), gcc[0].line), ("main.c", 3));
        let py = locations("Traceback (most recent call last):\n  File \"/usr/lib/python3/x.py\", line 4, in f\n  File \"app/main.py\", line 9, in <module>\n    foo()\nNameError: name 'foo' is not defined");
        assert_eq!((py[0].file.as_str(), py[0].line), ("app/main.py", 9));
        assert!(py[0].msg.contains("NameError"));
        assert_eq!(severity("test tests::adds ... FAILED\nassertion failed"), 1);
        assert_eq!(severity(""), 0);
    }

    #[test]
    fn shows_the_lines_around_the_error_from_another_machines_path() {
        let d = tmp();
        let root = d.to_str().unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        let body: String = (1..=40).map(|i| format!("line {i}\n")).collect();
        std::fs::write(d.join("src/lib.rs"), body).unwrap();
        let out = "error[E0425]: cannot find value `y`\n  --> D:\\work\\proj\\src\\lib.rs:20:5\n";
        let b = brief(root, out);
        assert!(b.contains("src/lib.rs:20: error[E0425]"), "{b}");
        assert!(b.contains(">20: line 20"), "{b}");
        assert!(b.contains(" 10: line 10") && b.contains(" 30: line 30"), "{b}");
        assert_eq!(line_in(root, out, "src/lib.rs"), Some(20));
        assert_eq!(line_in(root, out, "src/main.rs"), None);
    }

    #[test]
    fn remembers_fixes_and_finds_similar_ones() {
        let d = tmp();
        remember(&d, "error[E0599]: no method named `foo` found for struct `A`\n --> src/a.rs:3:7", "+fn foo() {}");
        remember(&d, "test x ... FAILED\nassertion `left == right` failed", "-1\n+2");
        let hit = similar(&d, "error[E0599]: no method named `bar` found for struct `B`\n --> src/b.rs:9:1", 2);
        assert_eq!(hit.len(), 1, "{hit:?}");
        assert!(hit[0].2.contains("fn foo"));
        assert!(past_fixes(&d, "error[E0599]: no method named `baz` found for struct `C`").contains("```diff"));
        assert!(past_fixes(&d, "something unrelated entirely").is_empty());
    }
}
