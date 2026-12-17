//! Errors right after an edit, before the model moves on.
//!
//! Small models fix their own mistakes far better with the exact error in
//! hand. After every write or edit, Ocadox runs a quick check for that file's
//! language and puts any errors in the tool result:
//!
//!   .py   python -m py_compile        .js .mjs .cjs  node --check
//!   .php  php -l                      .rb            ruby -c
//!   .sh   bash -n                     .go            gofmt -e
//!   .json parsed by Ocadox itself
//!
//! With `diagnostics.project` on (the default), projects with a
//! Cargo.toml get `cargo check` and TypeScript projects with a local tsc get
//! `tsc --noEmit`; errors in the edited file are listed first. Anything here
//! can be overridden per extension in `diagnostics.commands`.

use crate::engine::Engine;
use crate::hooks::quote;
use crate::proc;
use crate::run::Run;
use serde_json::json;
use std::path::Path;

const MAX_OUT: usize = 2500;

fn ext(path: &str) -> String {
    Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// The built-in quick check for a file, if its tool is installed.
fn builtin(ext: &str) -> Option<String> {
    let have = |b: &str| proc::which(b).is_some();
    Some(match ext {
        "py" => {
            let py = ["python3", "python"].into_iter().find(|p| have(p))?;
            format!("{py} -m py_compile {{file}}")
        }
        "js" | "mjs" | "cjs" if have("node") => "node --check {file}".into(),
        "php" if have("php") => "php -l {file}".into(),
        "rb" if have("ruby") => "ruby -c {file}".into(),
        "sh" | "bash" if have("bash") => "bash -n {file}".into(),
        "go" if have("gofmt") => "gofmt -e -l {file}".into(),
        _ => return None,
    })
}

/// A project-wide type check that covers this file, if the project has one.
fn project(root: &Path, ext: &str, state_dir: &Path) -> Option<String> {
    match ext {
        "rs" if root.join("Cargo.toml").is_file() && proc::which("cargo").is_some() => {
            // One shared target dir, so each run's worktree doesn't rebuild everything.
            let target = state_dir.join("cargo-target");
            let t = quote(&target.to_string_lossy());
            Some(if proc::shell("")[0].contains("powershell") { format!("$env:CARGO_TARGET_DIR={t}; cargo check --quiet --message-format short") } else { format!("CARGO_TARGET_DIR={t} cargo check --quiet --message-format short") })
        }
        "ts" | "tsx" | "mts" | "cts" if root.join("tsconfig.json").is_file() => {
            let local = ["node_modules/.bin/tsc", "node_modules/.bin/tsc.cmd"].into_iter().find(|p| root.join(p).is_file())?;
            Some(format!("{local} --noEmit --pretty false"))
        }
        _ => None,
    }
}

/// Put lines about `file` first and trim.
fn focus(out: &str, file: &str) -> String {
    let name = Path::new(file).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let (mine, rest): (Vec<&str>, Vec<&str>) = out.lines().filter(|l| !l.trim().is_empty()).partition(|l| l.contains(file) || (!name.is_empty() && l.contains(&name)));
    let mut s = mine.into_iter().chain(rest).collect::<Vec<_>>().join("\n");
    if s.len() > MAX_OUT {
        let mut cut = MAX_OUT;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("\n…");
    }
    s
}

/// Check `file` after an edit. None when there's nothing to report.
pub async fn check(engine: &Engine, run: &Run, file: &str) -> Option<String> {
    let spec = engine.cfg.read().unwrap().diagnostics.clone();
    if !spec.enabled {
        return None;
    }
    let e = ext(file);
    let root = run.sandbox.root();
    if e == "json" {
        let p = crate::tools::resolve(&root, file).ok()?;
        let text = std::fs::read_to_string(p).ok()?;
        return serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')).err().map(|err| format!("{file} isn't valid JSON: {err}"));
    }
    let mut cmds: Vec<String> = vec![];
    match spec.commands.get(&e) {
        Some(c) if c.trim().is_empty() => {}
        Some(c) => cmds.push(c.replace("{file}", &quote(file))),
        None => {
            if let Some(c) = builtin(&e) {
                cmds.push(c.replace("{file}", &quote(file)));
            }
            if spec.project {
                let state = engine.cfg.read().unwrap().state_dir();
                if let Some(c) = project(Path::new(&root), &e, &state) {
                    cmds.push(c);
                }
            }
        }
    }
    let mut problems = vec![];
    for c in cmds {
        let (r, _) = run.sandbox.command(&c, spec.timeout_secs, true).await;
        let bad = r.code != 0 || (c.starts_with("gofmt") && !r.err.trim().is_empty());
        engine.bus.emit(json!({"type": "diagnostics", "runId": run.id, "file": file, "command": c, "ok": !bad && !r.timed_out}));
        if r.timed_out || !bad {
            continue;
        }
        problems.push(format!("`{c}`:\n{}", focus(&format!("{}\n{}", r.out, r.err), file)));
    }
    (!problems.is_empty()).then(|| format!("Errors right after your edit. Fix these before moving on:\n{}", problems.join("\n\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_file_first() {
        let out = "src/other.rs:3:1: warning: x\nsrc/cart.rs:10:5: error: mismatched types\n";
        assert!(focus(out, "src/cart.rs").starts_with("src/cart.rs:10:5"));
    }
}
