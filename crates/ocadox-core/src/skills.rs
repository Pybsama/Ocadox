//! Skills: know-how an agent loads when a task calls for it.
//!
//! A skill is a folder with a SKILL.md: a name and a one-line description at
//! the top, then instructions (and any other files the instructions point
//! to: templates, examples, checklists). Agents see every skill's name and
//! description, and load the full text with the `skill` tool only when the
//! task matches, so a long list costs almost nothing. It's the same format as
//! OpenCode's and Claude's skills, so those folders work here too.
//!
//! Where they're read from (first found wins, yours over the built-ins):
//!   .ocadox/skills/<name>/SKILL.md          this project
//!   .opencode/skills, .opencode/skill,
//!   .claude/skills, .agents/skills         other tools' project skills
//!   ~/.ocadox/skills/<name>/SKILL.md        yours, for every project
//!
//! A few built-in skills are written for what small local models get wrong.

use crate::engine::Engine;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub dir: Option<PathBuf>,
    pub source: String,
}

impl Skill {
    pub fn to_json(&self) -> Value {
        json!({"name": self.name, "description": self.description, "source": self.source, "files": self.files()})
    }
    /// Other files in the skill's folder, which the instructions may point to.
    pub fn files(&self) -> Vec<String> {
        let Some(d) = &self.dir else { return vec![] };
        let mut out = vec![];
        walk(d, d, &mut out);
        out.retain(|f| f != "SKILL.md");
        out.sort();
        out
    }
}

fn walk(root: &Path, d: &Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            if out.len() < 200 {
                walk(root, &p, out);
            }
        } else if let Ok(r) = p.strip_prefix(root) {
            out.push(r.to_string_lossy().replace('\\', "/"));
        }
    }
}

const BUILTIN: &[(&str, &str)] = &[
    (
        "book-writing",
        "---\nname: book-writing\ndescription: Use when starting, outlining or writing a book (novel, novella, non-fiction), or when asked to write the next chapter. How to write a long book chapter by chapter so it stays consistent.\n---\n# Writing a book\n\nA book is too long to hold at once, so it lives in files and is written one chapter per task. Use the creative-writing skill too.\n\n## The files\n\n- `WRITING.md`: voice, point of view and tense, words to avoid, two example paragraphs.\n- `outline.md`: `# Title`, the premise, then one `## Chapter N: Title` section per chapter saying what happens, who's in it and how it ends.\n- `characters.md`: each character's look, wants, fears and way of talking.\n- `summaries.md`: one short paragraph per finished chapter: what happened, who changed, what's left open.\n- `chapters/01.md`, `chapters/02.md`, ... (two digits).\n\nStarting a new book: create any of these that are missing (keep files that exist), and fill the outline from what you were told. Ask nothing; mark guesses with (?) for the author to check.\n\n## Writing a chapter\n\n\"Write the next chapter\" means the first chapter in the outline with no file in chapters/.\n\n1. Read WRITING.md, characters.md, all of summaries.md, this chapter's section of the outline, and the last page of the previous chapter.\n2. Write the chapter in one go into chapters/NN.md, starting with `# Chapter N: Title`. Aim for the length you were given (about 3,000 words if none): scenes, not summary.\n3. Pick up exactly where the previous chapter ended: same time, place and mood, unless the outline says otherwise.\n4. Keep every name, place, date and fact consistent with characters.md and the summaries. A new named character or place goes into characters.md.\n5. End on something that pulls the reader on: a question, a turn, a decision.\n6. Add this chapter's summary to summaries.md (under `## Chapter N`).\n\n## Revising\n\nChange only what was asked. If a change affects later chapters (a name, an event), list them in your summary instead of rewriting them.\n",
    ),
    (
        "creative-writing",
        "---\nname: creative-writing\ndescription: Use when writing stories, lore, dialogue, quest text, character bios, store pages, trailers, marketing copy or posts. How to write in the project's own voice, concretely, without filler.\n---\n# Creative writing\n\n1. **Find the voice first.** If the project has a WRITING.md (or docs/writing.md, docs/lore.md, a style guide), read it and follow it: names, tone, words to avoid. Then read two or three existing pieces of the same kind (other dialogue, the current store page) and match them. Keep every name, place and fact consistent with what's already written; grep for a name before you invent one.\n2. **Know who reads it and where.** A store page sells in its first two lines; dialogue is spoken, short and in character; lore is read by fans who catch contradictions; a post is skimmed on a phone.\n3. **Concrete over vague.** Specific nouns, active verbs, one striking detail instead of three adjectives. Show what happens rather than telling how to feel. Cut \"truly\", \"very\", \"embark\", \"tapestry\", \"delve\", \"testament to\", \"in a world where\", and anything that sounds like an advert for nothing.\n4. **Vary the rhythm.** Mix short and long sentences. Don't start lines the same way. Each character sounds different: word choice, sentence length, what they care about.\n5. **Marketing copy:** lead with what the player or buyer gets, in plain words; one clear call to action; no claims you can't back up.\n6. **Check it.** Read it through once as the reader would and cut the weakest line. For dialogue or data files, keep the file's format exactly (JSON stays valid; keys unchanged).\n\nIf the project has no WRITING.md and you'll write more than once, suggest one: the voice in three words, names and their spellings, words to avoid, two short examples of the right tone.\n",
    ),
    (
        "debugging",
        "---\nname: debugging\ndescription: Use when something fails, a test is red, or behaviour is wrong and the cause isn't obvious. A step-by-step way to find the real cause before changing code.\n---\n# Debugging\n\nDon't change code until you know why it fails.\n\n1. **Reproduce.** Run the failing test or command with shell and read the whole error, from the top. Note the file and line it points to.\n2. **Read the code at that line**, and the function that called it. Use lookup to jump to definitions.\n3. **Say what you expected and what happened** in one sentence each. The difference is the bug.\n4. **Guess one cause and test it cheaply**: read the value, add a print, run one small test. If the guess is wrong, cross it off and guess again. Don't stack several changes on a guess.\n5. **Fix the cause, not the symptom.** Don't silence an error, widen a type to make it compile, or special-case the test's input.\n6. **Run the failing test again, then the whole suite**, to check nothing else broke.\n\nIf you're stuck after three guesses, hand the error and the code to the reason teammate with subagent.\n",
    ),
    (
        "writing-tests",
        "---\nname: writing-tests\ndescription: Use when adding or fixing tests, or when a task says to test something. How to write small tests that catch real bugs, in the project's own style.\n---\n# Writing tests\n\n1. **Find the existing tests first** (glob for test files) and copy their style: framework, file names, helpers, how they set up data. Don't add a new test framework.\n2. **One behaviour per test**, named for what it checks (\"rejects an empty email\", not \"test2\").\n3. **Cover the edges**: empty input, one item, many items, the boundary values (0, -1, the maximum), bad input and the error it should give.\n4. **Assert on results, not internals.** Check what the function returns or what changed, not which private helper it called.\n5. **No real network, clock or randomness** in tests: pass them in, or use the project's existing fakes.\n6. **Run the tests and watch a new one fail first** if you're testing a bug fix, so you know it tests the bug. Then make it pass.\n",
    ),
    (
        "ui-pages",
        "---\nname: ui-pages\ndescription: Use when building or changing a web page, component, form or layout. How to make UI that works, matches the design and can be checked.\n---\n# UI pages\n\n1. **Match what's there.** Read a neighbouring page or component and reuse its structure, class names, spacing and colours (or the project's design brief, if there is one). Don't invent a new style.\n2. **Real HTML for real things**: buttons are <button>, links are <a>, inputs have a <label>. Images need alt text.\n3. **Check every state**: empty, loading, error, a long name, many items, a narrow phone screen.\n4. **Look at it.** Open the page with the browser tool (open, then text, and any console errors). If you were given a screenshot or mockup, ask the vision teammate with subagent to compare your page with it, and fix what it points out.\n5. **Keep text short and plain**, and buttons named for what they do (\"Save changes\", not \"Submit\").\n",
    ),
    (
        "safe-refactor",
        "---\nname: safe-refactor\ndescription: Use when renaming, moving or restructuring code without changing what it does. How to change structure in small steps that keep the tests passing.\n---\n# Safe refactoring\n\n1. **Run the tests first** so you know they pass before you start.\n2. **Find every use** before renaming or moving something: lookup with what \"references\", then grep for the name as text too (strings, config, docs).\n3. **One small change at a time**, then run the tests. Rename, then move, then extract, not all at once.\n4. **Don't change behaviour** in a refactor. If you find a bug, note it and fix it separately.\n5. **Use replaceAll** in edit for a rename within a file, and check each file grep found.\n",
    ),
    (
        "small-model-habits",
        "---\nname: small-model-habits\ndescription: Use at the start of any coding task, or when you notice you're going in circles. Habits that keep work on track: look before editing, small edits, verify.\n---\n# Habits that keep work on track\n\n- **Look first**: glob and grep to find the right files, read before you edit. Most failed edits come from guessing what a file says.\n- **Copy oldString from what read showed you**, exactly, without the line numbers. Keep it short: just enough lines to be unique.\n- **One change, then check it**: run the tests or the command after each change, not at the end.\n- **If the same thing fails twice, change approach**: read more of the code, or ask a teammate with subagent. Don't retry the same edit.\n- **Keep a todo list** (todowrite) for anything with three or more parts, and mark items done as you go.\n- **Stop when it's done**: the tests pass and the task is met. Don't tidy unrelated code.\n",
    ),
];

/// Parse a SKILL.md; the folder name is the fallback name.
pub fn parse(fallback: &str, text: &str, dir: Option<PathBuf>, source: &str) -> Skill {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    let (front, body) = match t.strip_prefix("---").and_then(|r| r.split_once("\n---")) {
        Some((f, b)) => (f.to_string(), b.trim_start_matches(['-', '\r', '\n']).to_string()),
        None => (String::new(), t.to_string()),
    };
    let mut name = fallback.to_string();
    let mut description = String::new();
    for line in front.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim().trim_matches(['"', '\'']).to_string();
            match k.trim() {
                "name" if !v.is_empty() => name = v,
                "description" => description = v,
                _ => {}
            }
        }
    }
    if description.is_empty() {
        description = body.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("").chars().take(200).collect();
    }
    Skill { name: name.trim().to_lowercase().replace(' ', "-"), description, body: body.trim().to_string(), dir, source: source.into() }
}

fn user_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| PathBuf::from(h).join(".ocadox").join("skills"))
}

fn dirs(engine: &Engine) -> Vec<(PathBuf, &'static str)> {
    let cfg = engine.cfg.read().unwrap();
    let ws = PathBuf::from(&cfg.workspace);
    let mut v = vec![
        (cfg.state_dir().join("skills"), "this project"),
        (ws.join(".opencode/skills"), ".opencode/skills"),
        (ws.join(".opencode/skill"), ".opencode/skill"),
        (ws.join(".claude/skills"), ".claude/skills"),
        (ws.join(".agents/skills"), ".agents/skills"),
    ];
    if let Some(u) = user_dir() {
        v.push((u, "yours"));
    }
    v
}

pub fn list(engine: &Engine) -> Vec<Skill> {
    let mut out: Vec<Skill> = vec![];
    for (d, label) in dirs(engine) {
        let mut subs: Vec<PathBuf> = std::fs::read_dir(&d).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("SKILL.md").is_file()).collect();
        subs.sort();
        for s in subs {
            let folder = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let Ok(text) = std::fs::read_to_string(s.join("SKILL.md")) else { continue };
            let sk = parse(&folder, &text, Some(s.clone()), label);
            if !out.iter().any(|x| x.name == sk.name) {
                out.push(sk);
            }
        }
    }
    for (name, text) in BUILTIN {
        if !out.iter().any(|x| x.name == *name) {
            out.push(parse(name, text, None, "built in"));
        }
    }
    out
}

pub fn get(engine: &Engine, name: &str) -> Option<Skill> {
    let n = name.trim().to_lowercase().replace(' ', "-");
    list(engine).into_iter().find(|s| s.name == n)
}

/// The list agents see: one line each, so loading is their choice.
pub fn menu(engine: &Engine) -> String {
    let all = list(engine);
    if all.is_empty() {
        return String::new();
    }
    let mut s = String::from("Skills you can load with the skill tool when the task matches (load before you start that part):\n");
    for k in all.iter().take(40) {
        s += &format!("- {}: {}\n", k.name, k.description.chars().take(180).collect::<String>());
    }
    s
}

/// The `skill` tool: a skill's instructions, or one of its files.
pub fn load(engine: &Engine, name: &str, file: &str) -> Result<String> {
    let k = get(engine, name).ok_or_else(|| anyhow!("There's no skill called {name}. Skills: {}.", list(engine).iter().map(|s| s.name.clone()).collect::<Vec<_>>().join(", ")))?;
    if !file.trim().is_empty() {
        let dir = k.dir.as_ref().ok_or_else(|| anyhow!("The {} skill has no other files.", k.name))?;
        let rel = file.trim().trim_start_matches(['/', '\\']);
        if rel.split(['/', '\\']).any(|p| p == "..") {
            bail!("That file is outside the skill's folder.");
        }
        let p = dir.join(rel);
        let text = std::fs::read_to_string(&p).map_err(|_| anyhow!("The {} skill has no file {rel}. Its files: {}.", k.name, k.files().join(", ")))?;
        return Ok(text.chars().take(30_000).collect());
    }
    let files = k.files();
    let mut out = format!("Skill: {}\n\n{}", k.name, k.body);
    if !files.is_empty() {
        out += &format!("\n\nThis skill's other files (load one with the skill tool and file): {}", files.join(", "));
    }
    Ok(out)
}

/// Write a skill from the app's form, in this project or for every project.
pub fn save(engine: &Engine, name: &str, description: &str, body: &str, everywhere: bool) -> Result<String> {
    let name: String = name.trim().to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    if name.trim_matches('-').is_empty() {
        bail!("Give the skill a name.");
    }
    if description.trim().is_empty() {
        bail!("Say when to use it: agents choose skills by this line.");
    }
    if body.trim().is_empty() {
        bail!("Write the skill's instructions.");
    }
    let base = if everywhere { user_dir().ok_or_else(|| anyhow!("No home folder"))? } else { engine.cfg.read().unwrap().state_dir().join("skills") };
    let dir = base.join(&name);
    std::fs::create_dir_all(&dir)?;
    let p = dir.join("SKILL.md");
    std::fs::write(&p, format!("---\nname: {name}\ndescription: {}\n---\n{}\n", description.trim().replace('\n', " "), body.trim()))?;
    Ok(p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_skill_files() {
        let s = parse("folder-name", "---\nname: Pull Request\ndescription: \"Use when opening a PR\"\n---\n# PRs\nDo this.", None, "x");
        assert_eq!(s.name, "pull-request");
        assert_eq!(s.description, "Use when opening a PR");
        assert_eq!(s.body, "# PRs\nDo this.");
        let t = parse("plain", "# Title\n\nFirst real line.\n", None, "x");
        assert_eq!((t.name.as_str(), t.description.as_str()), ("plain", "First real line."));
        for (n, text) in BUILTIN {
            let b = parse(n, text, None, "built in");
            assert_eq!(&b.name, n);
            assert!(b.description.starts_with("Use "), "{n}");
        }
    }
}
