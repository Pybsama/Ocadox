//! Picking the project folder: browse the folders on this computer, and the
//! folders opened before. The desktop app opens the folder you pick (it
//! restarts on it) and remembers it, so next time it starts there.
//!
//! The list of recent folders is kept per computer, beside the global config:
//! `~/.config/ocadox/recent-folders.json` (`%APPDATA%\ocadox\` on Windows).

use crate::config::plain_path;
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// How many recent folders are kept.
const KEEP: usize = 10;

fn config_dir() -> PathBuf {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
    let xdg = std::env::var("XDG_CONFIG_HOME").or_else(|_| std::env::var("APPDATA")).unwrap_or_else(|_| format!("{home}/.config"));
    PathBuf::from(xdg).join("ocadox")
}

fn recent_file() -> PathBuf {
    config_dir().join("recent-folders.json")
}

fn home() -> Option<String> {
    std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).ok().filter(|h| !h.is_empty())
}

/// Is this folder a project (a git repository, or one with its own Ocadox config)?
fn is_project(p: &Path) -> bool {
    p.join(".git").exists() || p.join("ocadox.config.json").is_file()
}

/// The folders opened before, newest first, leaving out any that are gone.
pub fn recent() -> Vec<String> {
    recent_in(&recent_file())
}

fn recent_in(file: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let list: Vec<String> = serde_json::from_str(&text).unwrap_or_default();
    list.into_iter().filter(|p| Path::new(p).is_dir()).collect()
}

/// The folder opened last, if it's still there.
pub fn last() -> Option<String> {
    recent().into_iter().next()
}

/// Put a folder at the top of the recent list.
pub fn remember(path: &str) -> Result<()> {
    remember_in(&recent_file(), path)
}

fn remember_in(file: &Path, path: &str) -> Result<()> {
    let p = Path::new(path);
    if !p.is_dir() {
        bail!("There's no folder at {path}.");
    }
    let p = plain_path(p.canonicalize().unwrap_or_else(|_| p.to_path_buf()));
    let mut list = recent_in(file);
    list.retain(|x| *x != p);
    list.insert(0, p);
    list.truncate(KEEP);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, serde_json::to_string_pretty(&list)? + "\n")?;
    Ok(())
}

/// The recent folders with names, for the picker (`current` left out).
pub fn recent_json(current: &str) -> Value {
    let items: Vec<Value> = recent()
        .into_iter()
        .filter(|p| p != current)
        .map(|p| {
            let path = Path::new(&p);
            json!({"name": path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.clone()), "path": p, "project": is_project(path)})
        })
        .collect();
    json!(items)
}

/// The drives on Windows (C:\, D:\, ...), to go up to from a drive's top.
fn roots() -> Vec<String> {
    if cfg!(windows) {
        ('A'..='Z').map(|d| format!("{d}:\\")).filter(|d| Path::new(d).is_dir()).collect()
    } else {
        vec![]
    }
}

/// A folder's subfolders, for the picker: hidden ones left out, projects marked.
pub fn browse(path: &str) -> Result<Value> {
    let p = Path::new(path.trim());
    if path.trim().is_empty() {
        bail!("Type a folder's path, like {}.", home().unwrap_or_else(|| "/home/you/project".into()));
    }
    if !p.is_absolute() {
        bail!("Give the whole path of the folder, starting from {}.", if cfg!(windows) { "a drive, like C:\\" } else { "/" });
    }
    if !p.is_dir() {
        bail!("There's no folder at {path}.");
    }
    let p = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let rd = std::fs::read_dir(&p).map_err(|e| anyhow::anyhow!("Ocadox can't look inside {}: {e}", plain_path(p.clone())))?;
    let mut dirs: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(n, _)| !n.starts_with('.') && !n.starts_with('$'))
        .collect();
    dirs.sort_by_key(|(n, _)| n.to_lowercase());
    let dirs: Vec<Value> = dirs.into_iter().map(|(n, d)| json!({"name": n, "path": plain_path(d.clone()), "project": is_project(&d)})).collect();
    Ok(json!({
        "path": plain_path(p.clone()),
        "parent": p.parent().map(|q| plain_path(q.to_path_buf())),
        "project": is_project(&p),
        "dirs": dirs,
        "home": home(),
        "roots": roots(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("ocadox-projects-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn browse_lists_subfolders_and_marks_projects() {
        let t = tmp();
        std::fs::create_dir_all(t.as_path().join("game/.git")).unwrap();
        std::fs::create_dir_all(t.as_path().join("Notes")).unwrap();
        std::fs::create_dir_all(t.as_path().join(".hidden")).unwrap();
        std::fs::write(t.as_path().join("file.txt"), "x").unwrap();
        let r = browse(&t.as_path().to_string_lossy()).unwrap();
        let names: Vec<&str> = r["dirs"].as_array().unwrap().iter().map(|d| d["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["game", "Notes"]);
        assert_eq!(r["dirs"][0]["project"], true);
        assert_eq!(r["dirs"][1]["project"], false);
        assert!(r["parent"].is_string());
    }

    #[test]
    fn the_last_folder_opened_comes_first_and_gone_ones_drop_out() {
        let t = tmp();
        let file = t.as_path().join("conf/recent-folders.json");
        let (a, b) = (t.as_path().join("a"), t.as_path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let (a, b) = (plain_path(a.canonicalize().unwrap()), plain_path(b.canonicalize().unwrap()));
        remember_in(&file, &a).unwrap();
        remember_in(&file, &b).unwrap();
        remember_in(&file, &a).unwrap();
        assert_eq!(recent_in(&file), [a.clone(), b.clone()]);
        std::fs::remove_dir(&b).unwrap();
        assert_eq!(recent_in(&file), [a]);
        assert!(remember_in(&file, &b).is_err());
    }

    #[test]
    fn browse_says_what_is_wrong() {
        assert!(browse("").unwrap_err().to_string().starts_with("Type a folder's path"));
        assert!(browse("relative/path").unwrap_err().to_string().starts_with("Give the whole path"));
        let t = tmp();
        let gone = t.as_path().join("nope");
        assert!(browse(&gone.to_string_lossy()).unwrap_err().to_string().starts_with("There's no folder at"));
    }
}
