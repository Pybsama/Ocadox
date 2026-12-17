//! Books, written chapter by chapter. A book is a normal project folder:
//!
//!   WRITING.md      voice, tone, words to avoid
//!   outline.md      the plot, one "## Chapter N: Title" section per chapter
//!   characters.md   names, looks, how each one talks
//!   summaries.md    a short summary of every finished chapter
//!   chapters/01.md, 02.md, ...
//!
//! The model can't hold a whole novel, so each chapter is written from the
//! outline, the characters and the summaries, and adds its own summary for the
//! chapters after it. The creative-writing and book-writing skills carry the
//! how; this module sets the folder up, works out what's next and puts the
//! finished book together.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

const WRITING: &str = "# Voice\n\nThe voice in three words: (e.g. warm, wry, vivid)\n\nPoint of view and tense: (e.g. close third person, past tense)\n\n## Do\n\n- Concrete details and active verbs\n- Dialogue that sounds like each character\n\n## Avoid\n\n- delve, tapestry, embark, testament to, in a world where, a sense of\n- Explaining feelings the scene already shows\n\n## Two short examples of the right tone\n\n> (paste or write a paragraph that sounds right)\n\n> (and another)\n";

const CHARACTERS: &str = "# Characters\n\n## (Name)\n\n- Age, look:\n- Wants:\n- Afraid of:\n- How they talk:\n";

/// Set up a book folder (files that exist are left alone). Returns what was made.
pub fn scaffold(dir: &Path, title: &str, premise: &str) -> Result<Vec<String>> {
    std::fs::create_dir_all(dir.join("chapters")).with_context(|| format!("Couldn't create {}", dir.display()))?;
    let outline = format!(
        "# {title}\n\n{}\n\n## Chapter 1: (title)\n\n(What happens, who's in it, how it ends.)\n\n## Chapter 2: (title)\n\n(...)\n",
        if premise.is_empty() { "(The premise in two or three sentences.)".to_string() } else { premise.to_string() }
    );
    let files: [(&str, String); 4] = [
        ("WRITING.md", WRITING.into()),
        ("outline.md", outline),
        ("characters.md", CHARACTERS.into()),
        ("summaries.md", "# Chapter summaries\n\nOne short paragraph per finished chapter: what happened, who changed, what's left open.\n".into()),
    ];
    let mut made = vec![];
    for (name, body) in files {
        let p = dir.join(name);
        if !p.exists() {
            std::fs::write(&p, body)?;
            made.push(name.to_string());
        }
    }
    if !dir.join(".git").exists() && std::process::Command::new("git").args(["init", "-q"]).current_dir(dir).status().map(|s| s.success()).unwrap_or(false) {
        made.push("git".into());
    }
    Ok(made)
}

/// The outline's chapters, in order: (number, title).
pub fn outline(dir: &Path) -> Vec<(u32, String)> {
    let text = std::fs::read_to_string(dir.join("outline.md")).unwrap_or_default();
    let re = regex::Regex::new(r"(?im)^#{1,3}\s*chapter\s+(\d+)\s*[:.\-–—]?\s*(.*)$").unwrap();
    re.captures_iter(&text).filter_map(|c| Some((c[1].parse().ok()?, c[2].trim().to_string()))).collect()
}

/// Finished chapters: chapters/NN.md, in order.
pub fn chapters(dir: &Path) -> Vec<(u32, PathBuf)> {
    let mut v: Vec<(u32, PathBuf)> = std::fs::read_dir(dir.join("chapters"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let n = p.file_stem()?.to_str()?.trim_start_matches('0').parse::<u32>().ok().or_else(|| (p.file_stem()?.to_str()? == "00").then_some(0))?;
            (p.extension()?.to_str()? == "md").then_some((n, p))
        })
        .collect();
    v.sort();
    v
}

/// The task for the next chapter, or why there isn't one.
pub fn next_task(dir: &Path, words: u32) -> Result<(u32, String)> {
    if !dir.join("outline.md").is_file() {
        bail!("This folder isn't a book yet. Start one with ocadox book new \"Title\".");
    }
    let done = chapters(dir).last().map(|c| c.0).unwrap_or(0);
    let n = done + 1;
    let planned = outline(dir);
    let Some((_, title)) = planned.iter().find(|c| c.0 == n) else {
        bail!("The outline has no chapter {n}. {}", if planned.is_empty() { "Add sections like \"## Chapter 1: Title\" to outline.md." } else { "The book is drafted; add more chapters to the outline, or export it with ocadox book export." });
    };
    let title = if title.starts_with('(') { String::new() } else { format!(" (\"{title}\")") };
    Ok((
        n,
        format!(
            "Write chapter {n}{title} of the book, about {words} words, into chapters/{n:02}.md. Use the book-writing skill: read WRITING.md, characters.md, summaries.md and chapter {n} of outline.md first{}. Then add a short summary of chapter {n} to summaries.md.",
            if done > 0 { format!(", and the end of chapters/{done:02}.md so this one picks up from it") } else { String::new() }
        ),
    ))
}

/// Put the finished chapters together: book.md and book.html always, and
/// book.epub when pandoc is installed. Returns the files made.
pub async fn export(dir: &Path) -> Result<Vec<PathBuf>> {
    let parts = chapters(dir);
    if parts.is_empty() {
        bail!("There are no chapters yet (chapters/01.md, ...). Write one with ocadox book next.");
    }
    let title = std::fs::read_to_string(dir.join("outline.md")).ok().and_then(|t| t.lines().find_map(|l| l.strip_prefix("# ").map(|s| s.trim().to_string()))).unwrap_or_else(|| "Untitled".into());
    let mut md = format!("---\ntitle: \"{}\"\n---\n\n", title.replace('"', "'"));
    for (n, p) in &parts {
        let body = std::fs::read_to_string(p)?;
        let body = body.trim();
        // Each chapter starts with a heading; add one if the draft has none.
        if !body.starts_with('#') {
            let name = outline(dir).into_iter().find(|c| c.0 == *n).map(|c| c.1).filter(|t| !t.starts_with('(')).unwrap_or_default();
            md.push_str(&format!("# Chapter {n}{}\n\n", if name.is_empty() { String::new() } else { format!(": {name}") }));
        }
        md.push_str(body);
        md.push_str("\n\n");
    }
    let out = dir.join("book");
    std::fs::create_dir_all(&out)?;
    let md_path = out.join("book.md");
    std::fs::write(&md_path, &md)?;
    let body = md.split_once("\n---\n").map(|x| x.1).unwrap_or(&md);
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, pulldown_cmark::Parser::new(body));
    let html_path = out.join("book.html");
    std::fs::write(&html_path, format!("<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{t}</title><style>body{{max-width:36em;margin:3em auto;padding:0 1em;font:1.1rem/1.6 Georgia,serif}}h1{{margin-top:3em}}</style></head><body><h1>{t}</h1>{html}</body></html>", t = title.replace('<', "&lt;")))?;
    let mut made = vec![md_path.clone(), html_path];
    if crate::proc::which("pandoc").is_some() {
        let epub = out.join("book.epub");
        let r = crate::proc::run_str(&["pandoc", &md_path.to_string_lossy(), "-o", &epub.to_string_lossy(), "--toc"], Some(&dir.to_string_lossy()), 300).await;
        if r.code == 0 && epub.is_file() {
            made.push(epub);
        }
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_book_from_start_to_export() {
        let d = std::env::temp_dir().join(format!("ocadox-book-{:08x}", rand::random::<u32>()));
        let made = scaffold(&d, "The Glass Orchard", "A gardener finds a door in the last apple tree.").unwrap();
        assert!(made.contains(&"outline.md".to_string()) && made.contains(&"WRITING.md".to_string()));
        std::fs::write(d.join("outline.md"), "# The Glass Orchard\n\n## Chapter 1: The Door\n\nMara finds it.\n\n## Chapter 2 - Through\n\nShe goes in.\n").unwrap();
        assert_eq!(outline(&d), vec![(1, "The Door".to_string()), (2, "Through".to_string())]);
        let (n, task) = next_task(&d, 3000).unwrap();
        assert_eq!(n, 1);
        assert!(task.contains("chapters/01.md") && task.contains("summaries.md") && task.contains("The Door"), "{task}");
        std::fs::write(d.join("chapters/01.md"), "Mara knelt by the tree.").unwrap();
        let (n, task) = next_task(&d, 3000).unwrap();
        assert!(n == 2 && task.contains("end of chapters/01.md"), "{task}");
        std::fs::write(d.join("chapters/02.md"), "# Chapter 2\n\nInside, the light was green.").unwrap();
        assert!(next_task(&d, 3000).unwrap_err().to_string().contains("drafted"));
        assert!(crate::orchestrator::is_writing(&task), "chapter tasks go to the writer");
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn export_puts_the_chapters_together() {
        let d = std::env::temp_dir().join(format!("ocadox-book-{:08x}", rand::random::<u32>()));
        scaffold(&d, "Short", "").unwrap();
        std::fs::write(d.join("outline.md"), "# Short\n\n## Chapter 1: Start\n\n## Chapter 2: End\n").unwrap();
        std::fs::write(d.join("chapters/01.md"), "It *began*.").unwrap();
        std::fs::write(d.join("chapters/02.md"), "# Chapter 2: End\n\nIt ended.").unwrap();
        let made = export(&d).await.unwrap();
        let md = std::fs::read_to_string(d.join("book/book.md")).unwrap();
        assert!(md.contains("# Chapter 1: Start\n\nIt *began*.") && md.find("It *began*").unwrap() < md.find("It ended").unwrap(), "{md}");
        assert!(std::fs::read_to_string(d.join("book/book.html")).unwrap().contains("<em>began</em>"));
        if crate::proc::which("pandoc").is_some() {
            assert!(made.iter().any(|p| p.ends_with("book.epub")));
        }
        let _ = std::fs::remove_dir_all(d);
    }
}
