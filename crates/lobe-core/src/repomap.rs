//! A compact outline of the project: files plus the classes and functions in
//! them. Gives a small model the shape of the codebase without reading it all.
//! Regex per language, so no native dependencies; tree-sitter would be more
//! precise and is a good upgrade.

use crate::tools::project_files;
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;

fn patterns() -> Vec<(&'static [&'static str], Regex)> {
    let r = |p: &str| Regex::new(p).unwrap();
    vec![
        (&["rs"][..], r(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:fn|struct|enum|trait|impl|mod)\s+(\w+)")),
        (&["php"][..], r(r"(?m)^\s*(?:abstract\s+|final\s+|readonly\s+)*(?:class|interface|trait|enum)\s+(\w+)|^\s*(?:public|protected|private|static|\s)*function\s+(\w+)")),
        (&["js", "mjs", "cjs", "ts", "tsx", "jsx"][..], r(r"(?m)^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?(?:class|function)\s+(\w+)|^\s*(?:export\s+)?const\s+(\w+)\s*=\s*(?:async\s*)?\(")),
        (&["py"][..], r(r"(?m)^\s*(?:class|def|async def)\s+(\w+)")),
        (&["go"][..], r(r"(?m)^func\s+(?:\([^)]*\)\s*)?(\w+)|^type\s+(\w+)")),
        (&["java", "kt", "cs"][..], r(r"(?m)^\s*(?:public|private|protected|static|final|abstract|\s)*(?:class|interface|enum|record)\s+(\w+)")),
        (&["c", "h", "cpp", "hpp", "cc"][..], r(r"(?m)^[\w\*\s]+?\s+\**(\w+)\s*\([^;]*\)\s*\{")),
        (&["lua"][..], r(r"(?m)^\s*(?:local\s+)?function\s+([\w\.:]+)")),
        (&["rb"][..], r(r"(?m)^\s*(?:class|module|def)\s+([\w\.]+)")),
    ]
}

pub fn build(root: &str, max_chars: usize) -> String {
    let pats = patterns();
    let files = project_files(Path::new(root));
    let prefix = format!("{}/", root.trim_end_matches('/'));
    let mut lines = vec![];
    for f in &files {
        let rel = f.strip_prefix(&prefix).unwrap_or(f);
        let ext = Path::new(f).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let mut syms = BTreeSet::new();
        let mut order = vec![];
        if let Some((_, re)) = pats.iter().find(|(exts, _)| exts.contains(&ext.as_str())) {
            if std::fs::metadata(f).map(|m| m.len() < 400_000).unwrap_or(false) {
                if let Ok(src) = std::fs::read_to_string(f) {
                    for c in re.captures_iter(&src) {
                        let name = c.get(2).or_else(|| c.get(1)).map(|m| m.as_str()).unwrap_or("");
                        if !name.is_empty() && !["if", "for", "while", "switch", "return"].contains(&name) && syms.insert(name.to_string()) {
                            order.push(name.to_string());
                        }
                    }
                }
            }
        }
        if order.is_empty() {
            lines.push(rel.to_string());
        } else {
            order.truncate(14);
            lines.push(format!("{rel}: {}", order.join(", ")));
        }
    }
    let mut out = lines.join("\n");
    if out.len() > max_chars {
        let mut cut = max_chars;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str(&format!("\n… ({} files total; use list_files and search for the rest)", files.len()));
    }
    out
}
