//! Ocadox used to be called Lobe. The first time it runs, this moves what
//! Lobe kept to the new names, so nothing is lost: your home folder's
//! `.lobe` (keys, skills, workers, media, VPS list), a project's `.lobe`
//! folder and `lobe.config.json`, and the `.lobe/` line in its .gitignore.
//! Nothing is moved when the new name is already there.

use std::path::Path;

fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from)
}

fn rename(from: &Path, to: &Path) {
    if from.exists() && !to.exists() {
        if let Err(e) = std::fs::rename(from, to) {
            eprintln!("ocadox: couldn't move {} to {}: {e}", from.display(), to.display());
        }
    }
}

/// The home folder's things, once per process.
pub fn move_home() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(h) = home() else { return };
        rename(&h.join(".lobe"), &h.join(".ocadox"));
        rename(&h.join(".lobe-node-token"), &h.join(".ocadox-node-token"));
        let xdg = std::env::var_os("XDG_CONFIG_HOME").or_else(|| std::env::var_os("APPDATA")).map(std::path::PathBuf::from).unwrap_or_else(|| h.join(".config"));
        rename(&xdg.join("lobe"), &xdg.join("ocadox"));
    });
}

/// A project's things.
pub fn move_project(dir: &Path) {
    move_home();
    if !dir.join(".lobe").exists() && !dir.join("lobe.config.json").exists() {
        return;
    }
    rename(&dir.join(".lobe"), &dir.join(".ocadox"));
    rename(&dir.join("lobe.config.json"), &dir.join("ocadox.config.json"));
    let ignore = dir.join(".gitignore");
    if let Ok(text) = std::fs::read_to_string(&ignore) {
        let new: Vec<String> = text
            .lines()
            .map(|l| match l.trim() {
                ".lobe" | ".lobe/" | "/.lobe" | "/.lobe/" => l.replace(".lobe", ".ocadox"),
                "lobe.config.json" | "/lobe.config.json" => l.replace("lobe.config.json", "ocadox.config.json"),
                _ => l.to_string(),
            })
            .collect();
        let mut new = new.join("\n");
        if text.ends_with('\n') {
            new.push('\n');
        }
        if new != text {
            let _ = std::fs::write(&ignore, new);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_lobe_project_becomes_an_ocadox_project() {
        let d = std::env::temp_dir().join(format!("ocadox-oldname-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".lobe/skills")).unwrap();
        std::fs::write(d.join(".lobe/lessons.md"), "keep tests in tests/").unwrap();
        std::fs::write(d.join("lobe.config.json"), "{}").unwrap();
        std::fs::write(d.join(".gitignore"), "target/\n.lobe/\n/lobe.config.json\nlobes.txt\n").unwrap();
        super::move_project(&d);
        assert_eq!(std::fs::read_to_string(d.join(".ocadox/lessons.md")).unwrap(), "keep tests in tests/");
        assert!(d.join(".ocadox/skills").is_dir() && d.join("ocadox.config.json").is_file());
        assert!(!d.join(".lobe").exists() && !d.join("lobe.config.json").exists());
        assert_eq!(std::fs::read_to_string(d.join(".gitignore")).unwrap(), "target/\n.ocadox/\n/ocadox.config.json\nlobes.txt\n");

        // Never over the new name.
        std::fs::create_dir_all(d.join(".lobe")).unwrap();
        std::fs::write(d.join(".lobe/lessons.md"), "old").unwrap();
        super::move_project(&d);
        assert_eq!(std::fs::read_to_string(d.join(".ocadox/lessons.md")).unwrap(), "keep tests in tests/");
        let _ = std::fs::remove_dir_all(&d);
    }
}
