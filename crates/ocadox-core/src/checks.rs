//! The project's own checks, found from its files, for when ocadox.config.json
//! sets none. Without checks an agent can only say it's done; with them it has
//! to prove it, and Best-of-N can tell a good attempt from a bad one.

use std::path::Path;

/// Test commands for the project at `root`, one per kind of project found
/// there (a repo with a Rust crate and a web app gets both). Empty when
/// nothing recognisable is there.
pub fn detect(root: &Path) -> Vec<String> {
    let has = |f: &str| root.join(f).exists();
    let read = |f: &str| std::fs::read_to_string(root.join(f)).unwrap_or_default();
    let mut out: Vec<String> = vec![];

    if has("Cargo.toml") {
        out.push("cargo test".into());
    }

    if has("package.json") {
        let pkg: serde_json::Value = serde_json::from_str(read("package.json").trim_start_matches('\u{feff}')).unwrap_or_default();
        let test = pkg["scripts"]["test"].as_str().unwrap_or("");
        // npm init's placeholder fails on purpose; it isn't a real test.
        if !test.is_empty() && !test.contains("no test specified") {
            out.push(
                if has("pnpm-lock.yaml") {
                    "pnpm test"
                } else if has("yarn.lock") {
                    "yarn test"
                } else if has("bun.lockb") || has("bun.lock") {
                    "bun run test"
                } else {
                    "npm test"
                }
                .into(),
            );
        }
    }

    if has("deno.json") || has("deno.jsonc") {
        out.push("deno test".into());
    }

    if has("go.mod") {
        out.push("go test ./...".into());
    }

    let python = ["pyproject.toml", "setup.py", "setup.cfg", "pytest.ini", "tox.ini"].iter().any(|f| has(f));
    if python && python_tests(root) {
        out.push(format!("{} -m pytest -q", crate::compare::py()));
    }

    if has("composer.json") {
        let c: serde_json::Value = serde_json::from_str(read("composer.json").trim_start_matches('\u{feff}')).unwrap_or_default();
        if !c["scripts"]["test"].is_null() {
            out.push("composer test".into());
        }
    }

    if has("gradlew") || has("gradlew.bat") {
        out.push(if cfg!(windows) { "gradlew.bat test -q" } else { "./gradlew test -q" }.into());
    } else if has("pom.xml") {
        out.push("mvn -q test".into());
    }

    // A Makefile's test target, only when nothing more specific was found.
    if out.is_empty() && read("Makefile").lines().any(|l| l.starts_with("test:")) {
        out.push("make test".into());
    }
    out
}

/// Are there pytest-style tests? (pytest exits with an error when it finds none.)
fn python_tests(root: &Path) -> bool {
    if root.join("tests").is_dir() || root.join("test").is_dir() || root.join("conftest.py").is_file() {
        return true;
    }
    let is_test = |p: &Path| {
        let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        n.ends_with(".py") && (n.starts_with("test_") || n.ends_with("_test.py"))
    };
    let Ok(top) = std::fs::read_dir(root) else { return false };
    for e in top.flatten() {
        let p = e.path();
        if is_test(&p) {
            return true;
        }
        // One level down, for src/ layouts; skips hidden folders and virtualenvs.
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() && !name.starts_with('.') && !["node_modules", "venv", "env", "__pycache__", "target"].contains(&name.as_str()) {
            if let Ok(inner) = std::fs::read_dir(&p) {
                if inner.flatten().any(|f| is_test(&f.path())) {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::detect;

    fn dir(files: &[(&str, &str)]) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ocadox-checks-{:08x}", rand::random::<u32>()));
        for (f, body) in files {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finds_the_projects_own_tests() {
        let d = dir(&[("Cargo.toml", "[package]"), ("package.json", r#"{"scripts":{"test":"vitest run"}}"#), ("pnpm-lock.yaml", "")]);
        assert_eq!(detect(&d), vec!["cargo test", "pnpm test"]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn skips_placeholders_and_projects_without_tests() {
        let d = dir(&[("package.json", r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#), ("pyproject.toml", ""), ("app.py", "")]);
        assert!(detect(&d).is_empty());
        let _ = std::fs::remove_dir_all(d);
        let d = dir(&[("pyproject.toml", ""), ("src/pkg/__init__.py", ""), ("src/test_app.py", "")]);
        assert_eq!(detect(&d).len(), 1);
        assert!(detect(&d)[0].ends_with("-m pytest -q"));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_folder_with_nothing_recognisable_has_no_checks() {
        let d = dir(&[("README.md", "hi")]);
        assert!(detect(&d).is_empty());
        let _ = std::fs::remove_dir_all(d);
    }
}
