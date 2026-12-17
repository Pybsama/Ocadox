//! What every model should know about this project before it starts.
//!
//! - **Project instructions**: `AGENTS.md`, the open format most coding agents
//!   read (plus any nested `AGENTS.md` in folders a step works in). When there
//!   is no `AGENTS.md`, Ocadox falls back to the files other tools use:
//!   `CLAUDE.md`, `.cursorrules`, `.clinerules`, `.windsurfrules` and
//!   `.github/copilot-instructions.md`, so a project set up for another agent
//!   works here too.
//! - **Lessons**: short rules you taught Ocadox after a run ("tests live in
//!   tests/, not next to the code"). Stored in `.ocadox/lessons.md`.

use crate::engine::Engine;
use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

const MAX_CHARS: usize = 6000;
const MAX_LESSONS: usize = 60;
const FALLBACKS: [&str; 5] = ["CLAUDE.md", ".cursorrules", ".windsurfrules", ".github/copilot-instructions.md", ".clinerules"];

fn read(p: &Path) -> Option<String> {
    if p.is_dir() {
        // .clinerules can be a folder of Markdown files.
        let mut parts: Vec<(String, String)> = std::fs::read_dir(p)
            .ok()?
            .flatten()
            .filter(|e| e.path().extension().map(|x| x == "md").unwrap_or(false))
            .filter_map(|e| Some((e.file_name().to_string_lossy().to_string(), std::fs::read_to_string(e.path()).ok()?)))
            .collect();
        parts.sort();
        let t = parts.into_iter().map(|(_, t)| t).collect::<Vec<_>>().join("\n\n");
        return (!t.trim().is_empty()).then_some(t);
    }
    let t = std::fs::read_to_string(p).ok()?;
    (!t.trim().is_empty()).then_some(t)
}

/// Instruction files that apply to `files` (paths relative to `root`):
/// the root file first, then nested AGENTS.md from the outside in.
pub fn instruction_files(root: &Path, files: &[String]) -> Vec<(String, String)> {
    let mut out = vec![];
    if let Some(t) = read(&root.join("AGENTS.md")) {
        out.push(("AGENTS.md".to_string(), t));
    } else if let Some((name, t)) = FALLBACKS.iter().find_map(|f| read(&root.join(f)).map(|t| (f.to_string(), t))) {
        out.push((name, t));
    }
    let mut dirs: Vec<PathBuf> = vec![];
    for f in files {
        let mut d = Path::new(f).parent().map(Path::to_path_buf);
        while let Some(p) = d {
            if p.as_os_str().is_empty() {
                break;
            }
            if !dirs.contains(&p) {
                dirs.push(p.clone());
            }
            d = p.parent().map(Path::to_path_buf);
        }
    }
    dirs.sort_by_key(|d| d.components().count());
    for d in dirs {
        if d.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            continue;
        }
        let p = root.join(&d).join("AGENTS.md");
        if let Some(t) = read(&p) {
            out.push((format!("{}/AGENTS.md", d.to_string_lossy().replace('\\', "/")), t));
        }
    }
    out
}

fn lessons_path(engine: &Engine) -> PathBuf {
    engine.cfg.read().unwrap().state_dir().join("lessons.md")
}

pub fn lessons(engine: &Engine) -> Vec<String> {
    std::fs::read_to_string(lessons_path(engine))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().strip_prefix("- ").map(|x| x.trim().to_string()))
        .filter(|l| !l.is_empty())
        .collect()
}

fn write_lessons(engine: &Engine, list: &[String]) -> Result<()> {
    let body = format!("# Lessons\n\nThings you taught Ocadox about this project. Every step reads them.\n\n{}\n", list.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n"));
    std::fs::write(lessons_path(engine), body)?;
    Ok(())
}

pub fn add_lesson(engine: &Engine, text: &str) -> Result<Vec<String>> {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        bail!("Write the lesson first.");
    }
    if t.len() > 400 {
        bail!("Keep a lesson to one or two sentences.");
    }
    let mut list = lessons(engine);
    if !list.iter().any(|l| l.eq_ignore_ascii_case(&t)) {
        list.push(t);
    }
    if list.len() > MAX_LESSONS {
        let drop = list.len() - MAX_LESSONS;
        list.drain(..drop);
    }
    write_lessons(engine, &list)?;
    Ok(list)
}

pub fn remove_lesson(engine: &Engine, index: usize) -> Result<Vec<String>> {
    let mut list = lessons(engine);
    if index < list.len() {
        list.remove(index);
        write_lessons(engine, &list)?;
    }
    Ok(list)
}

/// The block that goes into planner and specialist prompts. Read from your
/// project folder (not the run's worktree), so uncommitted edits count.
pub fn block(engine: &Engine, files: &[String]) -> String {
    let root = PathBuf::from(&engine.cfg.read().unwrap().workspace);
    let mut out = String::new();
    for (name, text) in instruction_files(&root, files) {
        out.push_str(&format!("<project-instructions file=\"{name}\">\n{}\n</project-instructions>\n", text.trim()));
    }
    if out.len() > MAX_CHARS {
        let mut cut = MAX_CHARS;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("\n…(instructions cut to fit)\n</project-instructions>\n");
    }
    let lessons = lessons(engine);
    if !lessons.is_empty() {
        out.push_str(&format!("Lessons from earlier runs in this project (follow them):\n- {}\n", lessons.join("\n- ")));
    }
    if out.is_empty() {
        return out;
    }
    format!("Follow these project instructions; they override your defaults.\n{out}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_nested_and_fallbacks() {
        let d = std::env::temp_dir().join(format!("ocadox-ctx-{}", rand::random::<u32>()));
        std::fs::create_dir_all(d.join("web/ui")).unwrap();
        std::fs::write(d.join("CLAUDE.md"), "use tabs").unwrap();
        let got = instruction_files(&d, &["web/ui/app.js".into()]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "CLAUDE.md");

        std::fs::write(d.join("AGENTS.md"), "run npm test").unwrap();
        std::fs::write(d.join("web/AGENTS.md"), "web rules").unwrap();
        let got = instruction_files(&d, &["web/ui/app.js".into(), "../evil/x".into()]);
        let names: Vec<&str> = got.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(names, ["AGENTS.md", "web/AGENTS.md"], "AGENTS.md wins over CLAUDE.md; nested ones follow");
        let _ = std::fs::remove_dir_all(d);
    }
}
