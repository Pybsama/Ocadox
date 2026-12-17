//! Folder scope: a task limited to some folders of the project. Its agents can
//! read the whole project, for context, but only change files inside those
//! folders. `write` and `edit` refuse paths outside; shell commands start in
//! the folder, and anything a command changes outside it is undone at once.

use std::collections::BTreeMap;
use std::path::Path;

/// Folders as project-relative paths with forward slashes ("src/ui"). Empty
/// entries and "." (the whole project) are dropped.
pub fn normalize(folders: &[String]) -> Vec<String> {
    let mut out: Vec<String> = folders
        .iter()
        .flat_map(|f| f.split(','))
        .map(|f| f.trim().replace('\\', "/").trim_start_matches("./").trim_matches('/').to_string())
        .filter(|f| !f.is_empty() && f != ".")
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Is `rel` (project-relative) inside the scope? Everything is, with no scope.
pub fn allows(folders: &[String], rel: &str) -> bool {
    let rel = rel.replace('\\', "/");
    let rel = rel.trim_start_matches("./").trim_start_matches('/');
    folders.is_empty() || folders.iter().any(|f| rel == f || rel.starts_with(&format!("{f}/")))
}

/// "src/ui", or "src/ui and docs", for messages.
pub fn describe(folders: &[String]) -> String {
    match folders {
        [] => "the project".into(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

pub fn refusal(folders: &[String], rel: &str) -> String {
    format!("{rel} is outside this task's folder ({}). You can read files anywhere in the project, but only change files inside {}.", describe(folders), describe(folders))
}

/// The project's folders, two levels deep, for picking a scope. Skips hidden,
/// dependency and build folders.
pub fn list(root: &str) -> Vec<String> {
    const SKIP: [&str; 9] = ["node_modules", "vendor", "dist", "build", "target", "__pycache__", "venv", "out", "coverage"];
    let mut out = vec![];
    let mut level = vec![String::new()];
    for _ in 0..2 {
        let mut next = vec![];
        for rel in level {
            let Ok(rd) = std::fs::read_dir(Path::new(root).join(&rel)) else { continue };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if !e.path().is_dir() || name.starts_with('.') || SKIP.contains(&name.as_str()) {
                    continue;
                }
                let p = if rel.is_empty() { name } else { format!("{rel}/{name}") };
                out.push(p.clone());
                next.push(p);
            }
        }
        level = next;
    }
    out.sort();
    out
}

/// The folders that don't exist in the project, for a clear error up front.
pub fn missing(root: &str, folders: &[String]) -> Vec<String> {
    folders.iter().filter(|f| !Path::new(root).join(f).is_dir()).cloned().collect()
}

/// Files git reports as changed, with their contents (None: absent or too big
/// to keep), taken before a command so its own changes can be told apart.
pub type Snapshot = BTreeMap<String, Option<Vec<u8>>>;

const KEEP_BYTES: u64 = 4 * 1024 * 1024;

async fn changed_paths(root: &str) -> Vec<String> {
    let out = crate::proc::run_str(&["git", "status", "--porcelain", "-z", "--untracked-files=all"], Some(root), 30).await;
    let mut paths = vec![];
    let mut parts = out.out.split('\0').filter(|p| !p.is_empty());
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let (code, path) = entry.split_at(3);
        paths.push(path.to_string());
        // Renames and copies are followed by the original path.
        if code.starts_with('R') || code.starts_with('C') {
            if let Some(orig) = parts.next() {
                paths.push(orig.to_string());
            }
        }
    }
    paths
}

pub async fn snapshot(root: &str) -> Snapshot {
    let mut s = Snapshot::new();
    for p in changed_paths(root).await {
        let full = Path::new(root).join(&p);
        let keep = std::fs::metadata(&full).map(|m| m.is_file() && m.len() <= KEEP_BYTES).unwrap_or(false);
        s.insert(p, if keep { std::fs::read(&full).ok() } else { None });
    }
    s
}

/// Undo what happened outside the scope since `before`: files a command
/// created are removed, files it changed or deleted go back to how they were
/// (your own earlier changes to them included). Returns what was undone.
pub async fn undo_outside(root: &str, folders: &[String], before: &Snapshot) -> Vec<String> {
    if folders.is_empty() {
        return vec![];
    }
    let mut undone = vec![];
    let mut from_git = vec![];
    for p in changed_paths(root).await {
        if allows(folders, &p) {
            continue;
        }
        let full = Path::new(root).join(&p);
        let now = std::fs::read(&full).ok();
        match before.get(&p) {
            // Already changed before the command, and the same now: leave it.
            Some(Some(was)) if now.as_ref() == Some(was) => continue,
            Some(Some(was)) => {
                if let Some(parent) = full.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if std::fs::write(&full, was).is_ok() {
                    undone.push(p);
                }
            }
            // Too big to keep: can't put it back safely, so leave it.
            Some(None) => continue,
            // Clean before the command: back to the last commit.
            None => from_git.push(p),
        }
    }
    for p in from_git {
        let tracked = crate::proc::run_str(&["git", "ls-files", "--error-unmatch", "--", &p], Some(root), 30).await.code == 0;
        let ok = if tracked {
            crate::proc::run_str(&["git", "checkout", "HEAD", "--", &p], Some(root), 30).await.code == 0
        } else {
            let full = Path::new(root).join(&p);
            if full.is_dir() { std::fs::remove_dir_all(&full) } else { std::fs::remove_file(&full) }.is_ok()
        };
        if ok {
            undone.push(p);
        }
    }
    undone.sort();
    undone
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_rules() {
        let f = normalize(&["./src/ui/".into(), "docs, src\\ui".into(), ".".into()]);
        assert_eq!(f, vec!["docs", "src/ui"]);
        assert!(allows(&f, "src/ui/app.js"));
        assert!(allows(&f, "./docs/a.md"));
        assert!(!allows(&f, "src/uikit/x.js"), "a folder whose name starts the same isn't inside");
        assert!(!allows(&f, "README.md"));
        assert!(allows(&[], "anything"));
        assert_eq!(describe(&f), "docs and src/ui");
    }

    #[tokio::test]
    async fn your_own_changes_outside_the_folder_are_kept() {
        let d = std::env::temp_dir().join(format!("ocadox-scope-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(d.join("app")).unwrap();
        std::fs::create_dir_all(d.join("lib")).unwrap();
        let git = |a: &[&str]| assert!(std::process::Command::new("git").args(a).current_dir(&d).output().unwrap().status.success());
        git(&["init", "-q"]);
        std::fs::write(d.join("lib/a.txt"), "committed\n").unwrap();
        std::fs::write(d.join("app/b.txt"), "b\n").unwrap();
        git(&["add", "."]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
        let root = d.to_string_lossy().into_owned();
        // Yours, from before the task: an edit and a new file outside the folder.
        std::fs::write(d.join("lib/a.txt"), "your edit\n").unwrap();
        std::fs::write(d.join("notes.txt"), "yours\n").unwrap();
        let scope = vec!["app".to_string()];
        let before = snapshot(&root).await;
        // The command changes your edited file, adds a stray file, and works in app/.
        std::fs::write(d.join("lib/a.txt"), "command\n").unwrap();
        std::fs::write(d.join("stray.txt"), "x").unwrap();
        std::fs::write(d.join("app/b.txt"), "changed\n").unwrap();
        let undone = undo_outside(&root, &scope, &before).await;
        assert_eq!(undone, vec!["lib/a.txt", "stray.txt"]);
        assert_eq!(std::fs::read_to_string(d.join("lib/a.txt")).unwrap(), "your edit\n");
        assert_eq!(std::fs::read_to_string(d.join("notes.txt")).unwrap(), "yours\n");
        assert!(!d.join("stray.txt").exists());
        assert_eq!(std::fs::read_to_string(d.join("app/b.txt")).unwrap(), "changed\n");
        let _ = std::fs::remove_dir_all(d);
    }
}
