//! Work in a copy: a full copy of the project next to it (`<name>-copy`), for
//! Ocadox to change while you run and test it. Your main repository isn't
//! touched until you bring the changes back, which merges the copy's commits
//! into it. Like the Ocadox-dev copy, for any repository.
//!
//! The two know each other through `.ocadox/copy.json` in each, and the copy has
//! a git remote called `main` pointing at the original.

use crate::engine::Engine;
use crate::proc::run_str;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn link_file(dir: &Path) -> PathBuf {
    dir.join(".ocadox").join("copy.json")
}

fn read_link(dir: &Path) -> Value {
    std::fs::read_to_string(link_file(dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
}

fn write_link(dir: &Path, v: Value) -> Result<()> {
    std::fs::create_dir_all(dir.join(".ocadox"))?;
    std::fs::write(link_file(dir), serde_json::to_string_pretty(&v)?)?;
    Ok(())
}

async fn git(dir: &Path, args: &[&str]) -> crate::proc::Output {
    let mut a = vec!["git"];
    a.extend_from_slice(args);
    run_str(&a, Some(&dir.to_string_lossy()), 600).await
}

async fn toplevel(dir: &Path) -> Result<PathBuf> {
    let r = git(dir, &["rev-parse", "--show-toplevel"]).await;
    if r.code != 0 {
        bail!("Working in a copy needs the project in git. Run git init and commit your files first.");
    }
    Ok(PathBuf::from(r.out.trim()))
}

/// Where this project stands: a main repository with a copy, a copy of one, or neither.
pub fn info(engine: &Engine) -> Value {
    let ws = PathBuf::from(engine.cfg.read().unwrap().workspace.clone());
    let link = read_link(&ws);
    if let Some(main) = link["main"].as_str().filter(|m| Path::new(m).is_dir()) {
        return json!({"role": "copy", "main": main, "here": ws});
    }
    if let Some(copy) = link["copy"].as_str().filter(|c| Path::new(c).is_dir()) {
        return json!({"role": "main", "copy": copy, "here": ws});
    }
    json!({"role": "none", "here": ws})
}

/// Folders not worth copying: Ocadox's own state, and build output that's rebuilt.
const SKIP_TOP: [&str; 2] = [".ocadox", "target"];

fn copy_tree(from: &Path, to: &Path, top: bool) -> Result<u64> {
    std::fs::create_dir_all(to)?;
    let mut n = 0;
    for e in std::fs::read_dir(from)?.flatten() {
        let name = e.file_name();
        if top && SKIP_TOP.iter().any(|s| name == *s) {
            continue;
        }
        let (src, dst) = (e.path(), to.join(&name));
        let meta = std::fs::symlink_metadata(&src)?;
        if meta.file_type().is_symlink() {
            #[cfg(unix)]
            if let Ok(t) = std::fs::read_link(&src) {
                let _ = std::os::unix::fs::symlink(t, &dst);
            }
            continue;
        }
        if meta.is_dir() {
            n += copy_tree(&src, &dst, false)?;
        } else {
            std::fs::copy(&src, &dst).with_context(|| format!("Couldn't copy {}", src.display()))?;
            n += 1;
        }
    }
    Ok(n)
}

/// Make the copy (or return the one that's there).
pub async fn make(engine: &Engine) -> Result<Value> {
    let here = engine.cfg.read().unwrap().workspace.clone();
    let ws = toplevel(Path::new(&here)).await?;
    let current = info(engine);
    if current["role"] == "copy" {
        bail!("This already is a copy (of {}). Bring its changes back from here, or open the main repository to make a new copy.", current["main"].as_str().unwrap_or(""));
    }
    if current["role"] == "main" {
        return Ok(current);
    }
    let name = ws.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "project".into());
    let parent = ws.parent().map(Path::to_path_buf).unwrap_or_else(|| ws.clone());
    let mut dest = parent.join(format!("{name}-copy"));
    let mut i = 2;
    while dest.exists() {
        dest = parent.join(format!("{name}-copy-{i}"));
        i += 1;
    }
    engine.bus.emit(json!({"type": "copy", "state": "copying", "to": dest}));
    let (from, to) = (ws.clone(), dest.clone());
    let files = tokio::task::spawn_blocking(move || copy_tree(&from, &to, true)).await??;
    // The copy's git doesn't need the main repository's Ocadox worktrees.
    git(&dest, &["worktree", "prune"]).await;
    git(&dest, &["remote", "remove", "main"]).await;
    git(&dest, &["remote", "add", "main", &ws.to_string_lossy()]).await;
    // A config that names the main folder as its workspace would send the copy's work there.
    let cfg_file = dest.join("ocadox.config.json");
    if let Ok(text) = std::fs::read_to_string(&cfg_file) {
        if let Ok(mut raw) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
            if raw["workspace"].as_str().map(|w| Path::new(w).is_absolute()).unwrap_or(false) {
                raw["workspace"] = json!(".");
                std::fs::write(&cfg_file, serde_json::to_string_pretty(&raw)? + "\n")?;
            }
        }
    }
    write_link(&dest, json!({"main": ws}))?;
    write_link(&ws, json!({"copy": dest}))?;
    engine.bus.emit(json!({"type": "copy", "state": "made", "to": dest, "files": files}));
    Ok(json!({"role": "main", "copy": dest, "here": ws, "files": files}))
}

fn pair(engine: &Engine) -> Result<(PathBuf, PathBuf)> {
    let i = info(engine);
    match i["role"].as_str() {
        Some("copy") => Ok((PathBuf::from(i["main"].as_str().unwrap_or("")), PathBuf::from(i["here"].as_str().unwrap_or("")))),
        Some("main") => Ok((PathBuf::from(i["here"].as_str().unwrap_or("")), PathBuf::from(i["copy"].as_str().unwrap_or("")))),
        _ => bail!("There's no copy of this project yet. Make one first (ocadox copy, or Work in a copy in the app)."),
    }
}

/// Commit what's changed in `dir` (not Ocadox's own files), if anything.
async fn commit_all(dir: &Path, message: &str) -> Result<bool> {
    let st = git(dir, &["status", "--porcelain", "--", ".", ":(exclude).ocadox", ":(exclude)ocadox.config.json"]).await;
    if st.out.trim().is_empty() {
        return Ok(false);
    }
    git(dir, &["add", "-A", "--", ".", ":(exclude).ocadox", ":(exclude)ocadox.config.json"]).await;
    let has_name = !git(dir, &["config", "user.email"]).await.out.trim().is_empty();
    let mut args = vec![];
    if !has_name {
        args.extend(["-c", "user.name=Ocadox", "-c", "user.email=ocadox@localhost"]);
    }
    args.extend(["commit", "-q", "-m", message]);
    let r = git(dir, &args).await;
    if r.code != 0 {
        bail!("Couldn't save the copy's changes as a commit: {}", r.err.trim());
    }
    Ok(true)
}

/// Files git says are in the way of a pull (uncommitted, or not in git).
fn in_the_way(msg: &str) -> Vec<String> {
    let mut out = vec![];
    let mut listing = false;
    for l in msg.lines() {
        if l.contains("would be overwritten by merge") {
            listing = true;
        } else if listing && l.starts_with('\t') {
            out.push(l.trim().to_string());
        } else if listing {
            listing = false;
        }
    }
    out
}

/// Pull `from`'s commits into `into`. On conflicts nothing changes in `into`.
async fn pull(into: &Path, from: &Path, what: &str) -> Result<Value> {
    let before = git(into, &["rev-parse", "HEAD"]).await.out.trim().to_string();
    let mut r = git(into, &["pull", "--no-rebase", "--no-edit", &from.to_string_lossy(), "HEAD"]).await;
    // Files in the way that are exactly what's coming in (copied over when the
    // copy was made): step aside for them and try again. Any that differ are
    // your own newer work, so they stay and the pull stops.
    let blocked = in_the_way(&format!("{}\n{}", r.out, r.err));
    if r.code != 0 && !blocked.is_empty() {
        let same = |p: &String| std::fs::read(into.join(p)).ok().is_some_and(|a| std::fs::read(from.join(p)).ok().as_ref() == Some(&a));
        if blocked.iter().all(same) {
            for p in &blocked {
                if git(into, &["ls-files", "--error-unmatch", "--", p]).await.code == 0 {
                    git(into, &["checkout", "--", p]).await;
                } else {
                    let _ = std::fs::remove_file(into.join(p));
                }
            }
            r = git(into, &["pull", "--no-rebase", "--no-edit", &from.to_string_lossy(), "HEAD"]).await;
        } else {
            let mine: Vec<&String> = blocked.iter().filter(|p| !same(p)).collect();
            bail!("Couldn't bring {what}: {} in {} changed since the copy was made and isn't committed. Commit or stash it there, then try again.", mine.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "), into.display());
        }
    }
    if r.code != 0 {
        if into.join(".git").join("MERGE_HEAD").exists() {
            git(into, &["merge", "--abort"]).await;
        }
        let why = format!("{}\n{}", r.out.trim(), r.err.trim());
        let conflicted: Vec<&str> = why.lines().filter_map(|l| l.strip_prefix("CONFLICT ").and_then(|c| c.rsplit(" in ").next())).collect();
        if !conflicted.is_empty() {
            bail!("Couldn't bring {what} automatically: {} changed in both places. Nothing was changed. Resolve it with git (git pull {} HEAD), or undo one side's change.", conflicted.join(", "), from.display());
        }
        if why.contains("would be overwritten") {
            bail!("Couldn't bring {what}: you have unsaved changes to the same files in {}. Commit or stash them, then try again.", into.display());
        }
        bail!("Couldn't bring {what}: {}", why.trim());
    }
    let after = git(into, &["rev-parse", "HEAD"]).await.out.trim().to_string();
    if before == after {
        return Ok(json!({"commits": 0, "files": []}));
    }
    let commits = git(into, &["rev-list", "--count", &format!("{before}..{after}")]).await.out.trim().parse::<u64>().unwrap_or(0);
    let files: Vec<String> = git(into, &["diff", "--name-only", &before, &after]).await.out.lines().map(String::from).collect();
    Ok(json!({"commits": commits, "files": files}))
}

/// Bring the copy's changes back into the main repository. Anything not yet
/// committed in the copy is committed first. Works from either side.
pub async fn back(engine: &Engine) -> Result<Value> {
    let (main, copy) = pair(engine)?;
    commit_all(&copy, "Changes made in the Ocadox copy").await?;
    let r = pull(&main, &copy, "the changes back").await?;
    engine.bus.emit(json!({"type": "copy", "state": "back", "commits": r["commits"], "files": r["files"]}));
    Ok(json!({"main": main, "copy": copy, "commits": r["commits"], "files": r["files"],
        "note": "Files git doesn't track (ignored assets, builds) stay in the copy."}))
}

/// Bring the main repository's newer commits into the copy.
pub async fn update(engine: &Engine) -> Result<Value> {
    let (main, copy) = pair(engine)?;
    commit_all(&copy, "Changes made in the Ocadox copy").await?;
    let r = pull(&copy, &main, "the main repository's changes").await?;
    Ok(json!({"main": main, "copy": copy, "commits": r["commits"], "files": r["files"]}))
}
