//! Opening the terminal app (`ocadox chat`) from the desktop: in a new terminal
//! window from the Ocadox app or its tray icon, or from a shortcut on the
//! desktop that opens it on a project folder.

use anyhow::{anyhow, bail, Result};
use std::path::{Path, PathBuf};

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// The `ocadox` command: on the PATH, where the installer puts it, or next to this program.
pub fn find_ocadox() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "ocadox.exe" } else { "ocadox" };
    if let Some(p) = crate::proc::which("ocadox") {
        return Some(PathBuf::from(p));
    }
    let mut places = vec![];
    if let Ok(me) = std::env::current_exe() {
        if let Some(d) = me.parent() {
            places.push(d.join(exe));
        }
    }
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        places.push(PathBuf::from(l).join("Ocadox").join("bin").join(exe));
    }
    places.push(home().join(".local").join("bin").join(exe));
    places.push(home().join(".cargo").join("bin").join(exe));
    places.into_iter().find(|p| p.is_file() && p.file_stem().is_some_and(|s| s == "ocadox"))
}

pub fn missing() -> anyhow::Error {
    anyhow!(if cfg!(windows) {
        "The ocadox command isn't installed. In PowerShell: irm https://raw.githubusercontent.com/kennethyork/Ocadox/main/install.ps1 | iex (or build it: cargo build --release -p ocadox-cli)."
    } else {
        "The ocadox command isn't installed. In a terminal: curl -fsSL https://raw.githubusercontent.com/kennethyork/Ocadox/main/install.sh | sh (or build it: cargo build --release -p ocadox-cli)."
    })
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The commands that would open `ocadox chat` in `folder` in a new terminal
/// window, best first (the first that starts wins).
pub fn terminal_commands(ocadox: &Path, folder: &Path) -> Vec<Vec<String>> {
    let (l, f) = (ocadox.to_string_lossy().to_string(), folder.to_string_lossy().to_string());
    if cfg!(windows) {
        let mut v = vec![];
        if let Some(wt) = crate::proc::which("wt") {
            v.push(vec![wt, "-d".into(), f.clone(), "--title".into(), "Ocadox".into(), l.clone(), "chat".into()]);
        }
        v.push(vec!["cmd".into(), "/c".into(), "start".into(), String::new(), "/D".into(), f, "cmd".into(), "/k".into(), l, "chat".into()]);
        v
    } else if cfg!(target_os = "macos") {
        // Terminal opens a .command file in a new window.
        vec![vec!["open".into(), "-a".into(), "Terminal".into(), mac_script(ocadox, folder).to_string_lossy().into_owned()]]
    } else {
        let run = format!("cd {} && exec {} chat", sh_quote(&f), sh_quote(&l));
        vec![
            vec!["x-terminal-emulator".into(), "-e".into(), "sh".into(), "-c".into(), run.clone()],
            vec!["gnome-terminal".into(), "--".into(), "sh".into(), "-c".into(), run.clone()],
            vec!["konsole".into(), "-e".into(), "sh".into(), "-c".into(), run.clone()],
            vec!["kitty".into(), "sh".into(), "-c".into(), run.clone()],
            vec!["alacritty".into(), "-e".into(), "sh".into(), "-c".into(), run.clone()],
            vec!["xterm".into(), "-e".into(), "sh".into(), "-c".into(), run],
        ]
    }
}

fn mac_script(ocadox: &Path, folder: &Path) -> PathBuf {
    let p = std::env::temp_dir().join("ocadox-terminal.command");
    let _ = std::fs::write(&p, format!("#!/bin/sh\ncd {} && exec {} chat\n", sh_quote(&folder.to_string_lossy()), sh_quote(&ocadox.to_string_lossy())));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755));
    }
    p
}

/// Open the terminal app on `folder` in a new terminal window.
pub fn open_terminal(folder: &Path) -> Result<()> {
    let ocadox = find_ocadox().ok_or_else(missing)?;
    if !folder.is_dir() {
        bail!("There's no folder at {}.", folder.display());
    }
    for argv in terminal_commands(&ocadox, folder) {
        if crate::proc::which(&argv[0]).is_none() && !Path::new(&argv[0]).is_file() && argv[0] != "cmd" && argv[0] != "open" {
            continue;
        }
        let mut c = std::process::Command::new(&argv[0]);
        c.args(&argv[1..]).current_dir(folder);
        if c.spawn().is_ok() {
            return Ok(());
        }
    }
    bail!("Couldn't find a terminal to open. Open one yourself and run: ocadox chat")
}

/// The desktop folder (Windows may move it, into OneDrive for example).
fn desktop() -> PathBuf {
    if cfg!(windows) {
        let o = std::process::Command::new("powershell").args(["-NoProfile", "-Command", "[Environment]::GetFolderPath('Desktop')"]).output();
        if let Ok(o) = o {
            let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !p.is_empty() {
                return PathBuf::from(p);
            }
        }
    } else if let Ok(o) = std::process::Command::new("xdg-user-dir").arg("DESKTOP").output() {
        let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !p.is_empty() && Path::new(&p).is_dir() {
            return PathBuf::from(p);
        }
    }
    home().join("Desktop")
}

/// Put a shortcut on the desktop that opens the terminal app on `folder`.
/// `name` is what it's called ("Ocadox - Block-Worlds"); `into` overrides the
/// desktop folder (tests).
pub fn make_shortcut(folder: &Path, name: &str, into: Option<&Path>) -> Result<PathBuf> {
    let ocadox = find_ocadox().ok_or_else(missing)?;
    if !folder.is_dir() {
        bail!("There's no folder at {}.", folder.display());
    }
    let dir = into.map(Path::to_path_buf).unwrap_or_else(desktop);
    std::fs::create_dir_all(&dir)?;
    let name: String = name.chars().filter(|c| c.is_alphanumeric() || " -_.()".contains(*c)).collect();
    let (l, f) = (ocadox.to_string_lossy().to_string(), folder.to_string_lossy().to_string());
    if cfg!(windows) {
        let lnk = dir.join(format!("{name}.lnk"));
        // Windows Terminal if there is one, else the classic console.
        let (target, args) = match crate::proc::which("wt") {
            Some(wt) => (wt, format!("-d \"{f}\" --title Ocadox \"{l}\" chat")),
            None => ("cmd.exe".to_string(), format!("/k \"\"{l}\" chat\"")),
        };
        let ps = format!(
            "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.Arguments='{}';$s.WorkingDirectory='{}';$s.IconLocation='{},0';$s.Description='Ocadox in the terminal';$s.Save()",
            lnk.display().to_string().replace('\'', "''"),
            target.replace('\'', "''"),
            args.replace('\'', "''"),
            f.replace('\'', "''"),
            l.replace('\'', "''")
        );
        let o = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &ps]).output()?;
        if !o.status.success() || !lnk.is_file() {
            bail!("Couldn't make the shortcut: {}", String::from_utf8_lossy(&o.stderr).trim());
        }
        Ok(lnk)
    } else if cfg!(target_os = "macos") {
        let p = dir.join(format!("{name}.command"));
        std::fs::write(&p, format!("#!/bin/sh\ncd {} && exec {} chat\n", sh_quote(&f), sh_quote(&l)))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(p)
    } else {
        let p = dir.join(format!("{}.desktop", name.replace(" - ", "-").replace(' ', "-")));
        std::fs::write(&p, format!("[Desktop Entry]\nType=Application\nName={name}\nComment=Ocadox in the terminal\nExec=sh -c \"cd {} && exec {} chat\"\nPath={f}\nTerminal=true\nIcon=utilities-terminal\nCategories=Development;\n", sh_quote(&f), sh_quote(&l)))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
        }
        // GNOME runs desktop launchers only when they're marked trusted.
        let _ = std::process::Command::new("gio").args(["set", &p.to_string_lossy(), "metadata::trusted", "true"]).output();
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_paths_with_spaces_and_quotes() {
        assert_eq!(sh_quote("/a b/it's"), "'/a b/it'\\''s'");
        let cmds = terminal_commands(Path::new("/opt/ocadox"), Path::new("/home/k/My Game"));
        assert!(!cmds.is_empty());
        if !cfg!(windows) && !cfg!(target_os = "macos") {
            assert!(cmds[0].last().unwrap().contains("cd '/home/k/My Game' && exec '/opt/ocadox' chat"));
        }
    }
}
