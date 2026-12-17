//! Checks the polyglot grader with the exercises' own example solutions: each
//! should pass, and the untouched starting files should fail. Needs the
//! benchmark downloaded and the language toolchains, so it runs only when
//! OCADOX_POLYGLOT points at the checkout:
//!   OCADOX_POLYGLOT=~/.ocadox/benchmarks/polyglot-benchmark cargo test --test polyglot -- --nocapture

use ocadox_core::benchmark::{exercises, grade};
use std::path::{Path, PathBuf};

fn copy(from: &Path, to: &Path, ex: &ocadox_core::benchmark::Exercise) {
    // Everything but tests, docs and the example, like the runner's work folder.
    for e in walk(from) {
        let rel = e.strip_prefix(from).unwrap().to_string_lossy().replace('\\', "/");
        if rel.starts_with(".meta") || rel.starts_with(".docs") || rel.starts_with(".approaches") || ex.tests.contains(&rel) {
            continue;
        }
        let d = to.join(&rel);
        std::fs::create_dir_all(d.parent().unwrap()).unwrap();
        std::fs::copy(&e, d).unwrap();
    }
}

fn walk(d: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    for e in std::fs::read_dir(d).unwrap().flatten() {
        if e.path().is_dir() {
            v.extend(walk(&e.path()));
        } else {
            v.push(e.path());
        }
    }
    v
}

#[tokio::test]
async fn examples_pass_and_stubs_fail() {
    let Ok(root) = std::env::var("OCADOX_POLYGLOT") else { return };
    let root = PathBuf::from(root);
    let langs: Vec<String> = std::env::var("OCADOX_POLYGLOT_LANGS").unwrap_or_else(|_| "python,rust,go,javascript,cpp,java".into()).split(',').map(String::from).collect();
    let all = exercises(&root, &langs).unwrap();
    let npm = if langs.iter().any(|l| l == "javascript") { Some(ocadox_core::benchmark::js_modules(&root).await.unwrap()) } else { None };
    for lang in &langs {
        for ex in all.iter().filter(|e| &e.language == lang).take(2) {
            let cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(ex.dir.join(".meta/config.json")).unwrap()).unwrap();
            let examples: Vec<String> = cfg["files"]["example"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
            // The starting files fail.
            let stub = std::env::temp_dir().join(format!("pg-stub-{lang}")).join(&ex.name);
            let _ = std::fs::remove_dir_all(&stub);
            copy(&ex.dir, &stub, ex);
            let r = grade(ex, &stub, npm.as_deref()).await.unwrap();
            assert!(r.is_some(), "{} passed with the starting files", ex.key());
            // The example solution passes: each example file replaces the solution file with its extension.
            let good = std::env::temp_dir().join(format!("pg-good-{lang}")).join(&ex.name);
            let _ = std::fs::remove_dir_all(&good);
            copy(&ex.dir, &good, ex);
            for e in &examples {
                let ext = e.rsplit('.').next().unwrap();
                if let Some(sol) = ex.solution.iter().find(|s| s.ends_with(&format!(".{ext}"))) {
                    std::fs::copy(ex.dir.join(e), good.join(sol)).unwrap();
                }
            }
            let r = grade(ex, &good, npm.as_deref()).await.unwrap();
            assert!(r.is_none(), "{} failed with its example solution:\n{}", ex.key(), r.unwrap_or_default());
            println!("ok {}", ex.key());
        }
    }
}
