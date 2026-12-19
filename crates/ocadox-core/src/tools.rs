//! The tools agents can call, modelled on OpenCode's: read, edit, write,
//! shell, glob, grep, todowrite and subagent, plus Ocadox's own lookup,
//! find_code, docs, browser and note. With native tool calling a model can
//! make several calls in one turn; in text mode each reply is one JSON object
//! {"tool": "<name>", "args": {...}}.

use crate::mcp::McpClient;
use crate::repair::ToolSpec;
use crate::run::Run;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_RESULT: usize = 6000;

/// The tools agents get, shaped like OpenCode's: each has a name, a
/// description and a JSON schema for its input, so models that support native
/// tool calling get real tool definitions. Models that don't get the same list
/// as text and reply with one JSON object.
struct Def {
    name: &'static str,
    description: &'static str,
    params: fn() -> Value,
    example: &'static str,
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required})
}

const BUILTIN: &[Def] = &[
    Def {
        name: "read",
        description: "Read a file or list a directory. Each line comes back prefixed with its 1-based number as `<n>: `; the prefix isn't part of the file, so leave it out of edits. Reads up to 2000 lines at a time; use offset and limit for big files, and grep to find a spot first.",
        params: || obj(json!({"path": {"type": "string", "description": "File or directory to read"}, "offset": {"type": "integer", "description": "Line to start from (1-based)"}, "limit": {"type": "integer", "description": "How many lines to read (default and most 2000)"}}), &["path"]),
        example: r#"{"path": "src/main.rs", "offset": 1, "limit": 200}"#,
    },
    Def {
        name: "edit",
        description: "Change a file by replacing exact text. oldString must match the file exactly once, including indentation (copy it from read, without the line numbers); add surrounding lines to make it unique, or set replaceAll to change every occurrence. If there's no exact match it retries ignoring curly quotes, dash and space variants, then trailing spaces on each line. Line endings are kept.",
        params: || obj(json!({"path": {"type": "string", "description": "File to edit"}, "oldString": {"type": "string", "description": "Exact text to find"}, "newString": {"type": "string", "description": "Text to put in its place (different from oldString)"}, "replaceAll": {"type": "boolean", "description": "Replace every occurrence (default false)"}}), &["path", "oldString", "newString"]),
        example: r#"{"path": "src/a.rs", "oldString": "let x = 1;", "newString": "let x = 2;"}"#,
    },
    Def {
        name: "write",
        description: "Create a file, or overwrite one completely. Folders are created as needed. For changes to part of a file, use edit.",
        params: || obj(json!({"path": {"type": "string", "description": "File to write"}, "content": {"type": "string", "description": "The whole new content"}}), &["path", "content"]),
        example: r#"{"path": "src/new.rs", "content": "..."}"#,
    },
    Def {
        name: "shell",
        description: "Run a shell command in the project (sandboxed). Your test command and read-only commands run straight away; others may need approval. Returns the exit code and output. Prefer workdir over `cd`.",
        params: || obj(json!({"command": {"type": "string", "description": "The command to run"}, "workdir": {"type": "string", "description": "Folder in the project to run it in (default: the project root)"}, "timeout": {"type": "integer", "description": "Milliseconds before it's stopped (default 120000, most 600000)"}}), &["command"]),
        example: r#"{"command": "cargo test"}"#,
    },
    Def {
        name: "glob",
        description: "Find files by name pattern, newest first (for example \"**/*.ts\" or \"src/**/test_*.py\"; a pattern without / matches file names anywhere).",
        params: || obj(json!({"pattern": {"type": "string", "description": "Glob pattern"}, "path": {"type": "string", "description": "Folder to search (default: the project)"}, "limit": {"type": "integer", "description": "Most files to return (default 100)"}}), &["pattern"]),
        example: r#"{"pattern": "**/*.py"}"#,
    },
    Def {
        name: "grep",
        description: "Search file contents with a regular expression (or exact text with literal). Returns path:line: text for each match. Narrow it with path or include.",
        params: || obj(json!({"pattern": {"type": "string", "description": "Regular expression, or exact text with literal"}, "path": {"type": "string", "description": "File or folder to search (default: the project)"}, "include": {"type": "string", "description": "Only files matching this glob, like \"*.js\" or \"*.{ts,tsx}\""}, "literal": {"type": "boolean", "description": "Treat pattern as exact text (default false)"}, "caseSensitive": {"type": "boolean", "description": "Match case (default true)"}, "limit": {"type": "integer", "description": "Most matching lines (default 100)"}}), &["pattern"]),
        example: r#"{"pattern": "fn login", "include": "*.rs"}"#,
    },
    Def {
        name: "todowrite",
        description: "Keep a short to-do list for this task and update it as you go: mark one item in_progress at a time and completed as soon as it's done. Use it for work with three or more parts.",
        params: || obj(json!({"todos": {"type": "array", "description": "The whole updated list", "items": {"type": "object", "properties": {"content": {"type": "string"}, "status": {"type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"]}}, "required": ["content", "status"]}}}), &["todos"]),
        example: r#"{"todos": [{"content": "Add the route", "status": "in_progress"}, {"content": "Write a test", "status": "pending"}]}"#,
    },
    Def {
        name: "subagent",
        description: "Hand a question or a piece of work to another of your team's models and get its answer. agent: \"reason\" to think a problem through, \"vision\" to look at images or screenshots (name them in files), \"fast\" for quick writing, \"plan\" to order a big job, or the name of a custom agent listed in your task (like \"explore\" or \"review\"). It can read and search the project itself.",
        params: || obj(json!({"agent": {"type": "string", "description": "reason, vision, fast, plan, or a custom agent's name"}, "description": {"type": "string", "description": "3-5 word label"}, "prompt": {"type": "string", "description": "What it should find out or do"}, "files": {"type": "array", "items": {"type": "string"}, "description": "Files or images it should look at"}}), &["agent", "prompt"]),
        example: r#"{"agent": "reason", "description": "why login fails", "prompt": "Why does the login test get a 302?", "files": ["src/auth.py"]}"#,
    },
    Def {
        name: "skill",
        description: "Load a skill's instructions when the task matches its description (the list is in your task). Skills hold know-how for a kind of work: how to debug, write tests, build UI, refactor safely, and whatever this project has added. Use file to open one of the skill's other files.",
        params: || obj(json!({"name": {"type": "string", "description": "The skill's name"}, "file": {"type": "string", "description": "One of the skill's other files, if its instructions point to one"}}), &["name"]),
        example: r#"{"name": "debugging"}"#,
    },
    Def {
        name: "lookup",
        description: "Ask the language server about a symbol in a file: its definition, every reference, its type, or implementations. More exact than grep when names repeat.",
        params: || obj(json!({"symbol": {"type": "string"}, "path": {"type": "string", "description": "A file where the symbol appears"}, "line": {"type": "integer", "description": "Line where it appears, if you know it"}, "what": {"type": "string", "enum": ["definition", "references", "type", "implementations"]}}), &["symbol", "path"]),
        example: r#"{"symbol": "save", "path": "src/store.py", "line": 42, "what": "definition"}"#,
    },
    Def {
        name: "find_code",
        description: "Find code by what it does when you don't know its name.",
        params: || obj(json!({"query": {"type": "string", "description": "What the code does, in words"}}), &["query"]),
        example: r#"{"query": "where passwords are checked"}"#,
    },
    Def {
        name: "docs",
        description: "Look up a library's real API at the exact version this project uses (READMEs and public signatures). Use it before calling a library function you're not sure about.",
        params: || obj(json!({"package": {"type": "string", "description": "Package name, if you know it"}, "query": {"type": "string", "description": "What you want to do"}}), &["query"]),
        example: r#"{"package": "serde_json", "query": "parse a string into a value"}"#,
    },
    Def {
        name: "browser",
        description: "Open a page from the project (or localhost) in a real headless browser and use it: open, click, type, press, wait_for, text, eval. Returns what happened, the page text and any console errors.",
        params: || obj(json!({"actions": {"type": "array", "description": "Steps like {\"open\": \"index.html\"}, {\"click\": \"#start\"}, {\"type\": [\"#name\", \"Ada\"]}, {\"press\": \"Enter\"}, {\"text\": \"main\"}", "items": {"type": "object"}}}), &["actions"]),
        example: r##"{"actions": [{"open": "index.html"}, {"click": "#start"}, {"text": "main"}]}"##,
    },
    Def {
        name: "make_image",
        description: "Make an image with a local image model and save it in the project: sprites, textures, icons, backgrounds, illustrations, marketing art. Describe exactly what should be in it (subject, style, colors, background). quality \"fast\" takes seconds; \"quality\" is slower and better, and better with text in the picture.",
        params: || obj(json!({"prompt": {"type": "string", "description": "What the image shows, in detail"}, "path": {"type": "string", "description": "Where to save it: .png, .jpg or .webp"}, "width": {"type": "integer"}, "height": {"type": "integer"}, "quality": {"type": "string", "enum": ["fast", "quality"]}}), &["prompt", "path"]),
        example: r#"{"prompt": "pixel art gold coin with a star, transparent background, game sprite", "path": "assets/coin.png", "width": 512, "height": 512}"#,
    },
    Def {
        name: "make_video",
        description: "Make a short video clip with a local video model and save it in the project: animated backgrounds, trailers, effects. Takes minutes. Describe the scene and the motion.",
        params: || obj(json!({"prompt": {"type": "string", "description": "The scene and what moves"}, "path": {"type": "string", "description": "Where to save it: .webm, .webp or .avi"}, "seconds": {"type": "number", "description": "1 to 10, default 2"}, "quality": {"type": "string", "enum": ["fast", "quality"]}}), &["prompt", "path"]),
        example: r#"{"prompt": "slow camera pan over a misty pixel-art forest at dawn", "path": "assets/intro.webm", "seconds": 3}"#,
    },
    Def {
        name: "paint",
        description: "Paint a picture with the owner's own art engine (Kenneth York's Art, no AI) and save it as a PNG: key art, backgrounds, thumbnails, posters in the artist's style. style \"mine\" is the artist's signature style; subjects like \"landscape\", \"seaside\", \"castles\". With a photo (for example a game screenshot) it repaints the photo: styles like \"mine\", \"oil\", \"watercolour\", \"impressionist\", \"kintsugi\". The same seed and style always give the same picture.",
        params: || obj(json!({"style": {"type": "string"}, "path": {"type": "string", "description": "Where to save it (.png)"}, "seed": {"type": "integer", "description": "Optional; a new one each time if left out"}, "photo": {"type": "string", "description": "Optional: a project image to repaint"}}), &["style", "path"]),
        example: r#"{"style": "mine", "photo": "screenshots/level1.png", "path": "marketing/level1-painted.png"}"#,
    },
    Def {
        name: "paint_video",
        description: "Record a process video of the owner's art engine painting a picture stroke by stroke (no AI), for social posts and trailers. Takes as long as the video (real time). shape: vt (vertical 9:16), sq (square), ig (4:5), hz (16:9). Saved as MP4 where the browser can, else WebM.",
        params: || obj(json!({"style": {"type": "string"}, "path": {"type": "string"}, "seconds": {"type": "integer", "description": "5 to 600, default 30"}, "shape": {"type": "string", "enum": ["vt", "sq", "ig", "hz"]}, "seed": {"type": "integer"}, "photo": {"type": "string"}, "sound": {"type": "boolean", "description": "Ambient sound; default off"}}), &["style", "path"]),
        example: r#"{"style": "mine", "path": "marketing/painting.mp4", "seconds": 70, "shape": "vt"}"#,
    },
    Def {
        name: "promo",
        description: "Make a finished promotional piece (no AI): one of the owner's paintings with a headline, optional subtitle and button line (\"Play free on Steam\", \"Prints available\") and a logo, laid out for where it'll be posted: thumbnail (YouTube 16:9), square, portrait (4:5 feed), story (9:16 Shorts/Reels/TikTok), banner (3:1 header), poster (2:3). Use a game screenshot as photo to promote a game in the artist's style.",
        params: || obj(json!({"kind": {"type": "string", "enum": ["thumbnail", "square", "portrait", "story", "banner", "poster"]}, "title": {"type": "string", "description": "The headline: short and bold"}, "subtitle": {"type": "string"}, "cta": {"type": "string", "description": "Button line, e.g. Play free"}, "path": {"type": "string", "description": "Where to save it (.png)"}, "style": {"type": "string", "description": "Painting style; default mine"}, "seed": {"type": "integer"}, "photo": {"type": "string", "description": "Optional image to repaint, e.g. a game screenshot"}, "logo": {"type": "string", "description": "Optional logo image (PNG with transparency works best)"}, "font": {"type": "string", "enum": ["sans", "serif"]}}), &["kind", "title", "path"]),
        example: r#"{"kind": "thumbnail", "title": "Block Worlds is out", "cta": "Play free", "photo": "screenshots/world.png", "path": "marketing/launch-thumb.png"}"#,
    },
    Def {
        name: "web_read",
        description: "Read a public web page (docs, a changelog, an issue, an article). With a question, a local model reads the whole page for you and returns just what answers it; without one you get the page's text. save keeps the text: as a project file, or on your desk (desk/name.md) if you're a worker.",
        params: || obj(json!({"url": {"type": "string"}, "question": {"type": "string", "description": "What you need from the page"}, "save": {"type": "string", "description": "Optional file to keep the page text in"}}), &["url"]),
        example: r#"{"url": "https://docs.rs/serde/latest/serde/", "question": "How do I rename a field when serializing?"}"#,
    },
    Def {
        name: "web_search",
        description: "Search the web and get the top results: title, address and a snippet each. Then read the useful ones with web_read.",
        params: || obj(json!({"query": {"type": "string"}}), &["query"]),
        example: r#"{"query": "tauri 2 window always on top"}"#,
    },
    Def {
        name: "desk",
        description: "Your own desk as a worker, kept between jobs and projects: list it, read a file from it, or write one (notes, drafts, plans, snippets you'll reuse).",
        params: || obj(json!({"action": {"type": "string", "enum": ["list", "read", "write"]}, "path": {"type": "string", "description": "Like notes/launch-plan.md"}, "content": {"type": "string", "description": "For write"}}), &["action"]),
        example: r#"{"action": "write", "path": "notes/block-worlds.md", "content": "Saves live in saves/; the tests run with cargo test."}"#,
    },
    Def {
        name: "remember",
        description: "Save a note to your own memory as a worker, to see in every future job: how the owner likes things, facts about their projects, what worked or didn't. One short sentence.",
        params: || obj(json!({"note": {"type": "string"}}), &["note"]),
        example: r#"{"note": "The owner wants game sound effects saved under audio/sfx/ as .wav"}"#,
    },
    Def {
        name: "speak",
        description: "Make a spoken voice line with a local voice model and save it as a .wav: game dialogue, narration for trailers and art videos, announcer lines. voice describes how it should sound (\"gruff old dwarf, slow, amused\", \"warm female narrator, calm\"); like is a short clip of a voice to sound like. Takes seconds to a minute.",
        params: || obj(json!({"text": {"type": "string", "description": "What is said"}, "path": {"type": "string", "description": "Where to save it (.wav)"}, "voice": {"type": "string", "description": "How the voice sounds: age, gender, accent, mood, pace"}, "like": {"type": "string", "description": "Optional: a project audio clip (3 to 15 seconds) of the voice to copy"}, "like_text": {"type": "string", "description": "Optional: what is said in that clip"}, "language": {"type": "string", "description": "Default English"}}), &["text", "path"]),
        example: r#"{"text": "Ye dare enter the mines? Then mind the dark.", "voice": "gruff old dwarf, low and slow, a little amused", "path": "audio/voice/dwarf_greeting.wav"}"#,
    },
    Def {
        name: "make_music",
        description: "Make music with a local music model and save it (.mp3, .wav or .flac): game soundtracks and loops, trailer music, songs with sung lyrics, music for art videos. Describe genre, mood, instruments and tempo. Leave lyrics out for an instrumental; for a song, write lyrics with [verse] and [chorus] tags. Takes a minute or more.",
        params: || obj(json!({"prompt": {"type": "string", "description": "Genre, mood, instruments, tempo"}, "path": {"type": "string"}, "lyrics": {"type": "string", "description": "Optional sung lyrics"}, "seconds": {"type": "integer", "description": "10 to 600, default 60"}, "seed": {"type": "integer"}}), &["prompt", "path"]),
        example: r#"{"prompt": "calm fantasy village theme, harp and flute, soft strings, 90 bpm, loopable", "path": "audio/music/village.mp3", "seconds": 90}"#,
    },
    Def {
        name: "make_sound",
        description: "Make a game sound effect instantly with a synthesizer (no AI) and save it as .wav: coin, jump, laser, explosion, hit, powerup, blip, click. Each seed gives a different variation of the same kind; the same seed always gives the same sound.",
        params: || obj(json!({"kind": {"type": "string", "enum": crate::sfx::KINDS}, "path": {"type": "string", "description": "Where to save it (.wav)"}, "seed": {"type": "integer"}}), &["kind", "path"]),
        example: r#"{"kind": "coin", "path": "audio/sfx/coin.wav", "seed": 12}"#,
    },
    Def {
        name: "mix_audio",
        description: "Put music or a voice-over on a video (needs ffmpeg): for trailers, promos and art process videos. Replaces the video's sound, or mixes with it when keep is true. The video picture is copied unchanged; the result ends with the video.",
        params: || obj(json!({"video": {"type": "string"}, "audio": {"type": "string"}, "path": {"type": "string", "description": "Where to save the result (.mp4, .mkv or .mov)"}, "volume": {"type": "number", "description": "Audio volume, default 1"}, "keep": {"type": "boolean", "description": "Keep the video's own sound and mix this in"}}), &["video", "audio", "path"]),
        example: r#"{"video": "marketing/painting.mp4", "audio": "audio/music/calm.mp3", "path": "marketing/painting-music.mp4"}"#,
    },
    Def {
        name: "see",
        description: "Look at an image or video in the project (a screenshot, a mockup, a sprite you made, a recording of a bug) and get an answer to a question about it from a vision model.",
        params: || obj(json!({"path": {"type": "string"}, "question": {"type": "string", "description": "What you want to know about it"}}), &["path", "question"]),
        example: r#"{"path": "assets/coin.png", "question": "Is the background transparent, and does it read as a coin at small size?"}"#,
    },
    Def {
        name: "note",
        description: "Leave a note on the shared task board for other steps and teammates.",
        params: || obj(json!({"text": {"type": "string"}}), &["text"]),
        example: r#"{"text": "Auth lives in src/auth.rs"}"#,
    },
    Def {
        name: "finish",
        description: "Say you're done, with a one or two sentence summary. (Replying without a tool call also ends your turn.) Ocadox runs the checks first; if they fail you'll get the error to fix.",
        params: || obj(json!({"summary": {"type": "string"}}), &["summary"]),
        example: r#"{"summary": "..."}"#,
    },
];

/// Older tool names, still accepted (models trained on them, text mode, scripts).
const ALIASES: &[(&str, &[&str])] = &[
    ("list_files", &[]),
    ("read_file", &["path"]),
    ("search", &["pattern"]),
    ("find_symbol", &["name"]),
    ("write_file", &["path", "content"]),
    ("edit_file", &["path", "find", "replace"]),
    ("run_command", &["command"]),
    ("ask", &["question"]),
    ("bash", &["command"]),
    ("task", &["prompt"]),
];

pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub args: String,
    pub required: Vec<String>,
    pub params: Value,
}

/// Every tool for a task: the built-in ones, and each connection's that fit
/// it (see connections.rs: only connections the task is about, and only
/// their best-fitting tools when they have many).
pub fn specs(mcp: &[Arc<McpClient>], task: &str) -> Vec<ToolInfo> {
    let mut v: Vec<ToolInfo> = BUILTIN
        .iter()
        .map(|d| {
            let params = (d.params)();
            let required = params["required"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            ToolInfo { name: d.name.to_string(), description: d.description.to_string(), args: d.example.to_string(), required, params }
        })
        .collect();
    for c in mcp {
        if !crate::connections::relevant(&c.when, &c.name, task) {
            continue;
        }
        for t in crate::connections::best_tools(c.tools(), c.max_tools, task) {
            let mut params = t["inputSchema"].clone();
            if !params.is_object() {
                params = obj(json!({}), &[]);
            }
            v.push(ToolInfo {
                name: format!("{}.{}", c.name, t["name"].as_str().unwrap_or("")),
                description: t["description"].as_str().unwrap_or("").to_string(),
                args: t["inputSchema"]["properties"].to_string(),
                required: t["inputSchema"]["required"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
                params,
            });
        }
    }
    v
}

/// Native tool definitions, in the OpenAI format both Ollama and OpenAI-style servers take.
pub fn definitions(specs: &[ToolInfo]) -> Value {
    Value::Array(
        specs
            .iter()
            .map(|s| json!({"type": "function", "function": {"name": s.name.replace('.', "__"), "description": s.description, "parameters": s.params}}))
            .collect(),
    )
}

/// The definitions for just these tools (read-only helpers, for subagents).
pub fn definitions_for(names: &[&str]) -> Value {
    let specs: Vec<ToolInfo> = specs(&[], "").into_iter().filter(|s| names.contains(&s.name.as_str())).collect();
    definitions(&specs)
}

pub fn repair_specs(specs: &[ToolInfo]) -> Vec<(String, ToolSpec)> {
    let mut v: Vec<(String, ToolSpec)> = specs.iter().map(|s| (s.name.clone(), ToolSpec { required: s.required.clone() })).collect();
    v.extend(ALIASES.iter().map(|(n, r)| (n.to_string(), ToolSpec { required: r.iter().map(|x| x.to_string()).collect() })));
    v
}

pub fn describe(specs: &[ToolInfo]) -> String {
    specs.iter().map(|s| format!("- {}: {} args: {}\n", s.name, s.description, s.args)).collect()
}

/// An old tool name and its arguments, in today's shape. MCP names come back from
/// native calls with `__` in place of the dot (dots aren't allowed in tool names).
pub fn canonical(tool: &str, args: &Map<String, Value>) -> (String, Map<String, Value>) {
    let mut a = args.clone();
    let mv = |a: &mut Map<String, Value>, from: &str, to: &str| {
        if let Some(v) = a.remove(from) {
            a.entry(to.to_string()).or_insert(v);
        }
    };
    let name = match tool {
        "list_files" => {
            let p = a.remove("path");
            a.clear();
            a.insert("pattern".into(), json!("**/*"));
            if let Some(p) = p {
                a.insert("path".into(), p);
            }
            "glob"
        }
        "read_file" => {
            let start = a.remove("start").and_then(|v| v.as_u64());
            let end = a.remove("end").and_then(|v| v.as_u64());
            if let Some(s) = start {
                a.insert("offset".into(), json!(s));
            }
            if let (Some(e), s) = (end, start.unwrap_or(1)) {
                a.insert("limit".into(), json!(e.saturating_sub(s) + 1));
            }
            "read"
        }
        "search" => "grep",
        "write_file" => "write",
        "edit_file" => {
            mv(&mut a, "find", "oldString");
            mv(&mut a, "replace", "newString");
            "edit"
        }
        "run_command" | "bash" => "shell",
        "ask" | "task" => {
            mv(&mut a, "ocadox", "agent");
            mv(&mut a, "question", "prompt");
            mv(&mut a, "subagent_type", "agent");
            "subagent"
        }
        t if t.contains("__") && !t.starts_with("__") => return (t.replacen("__", ".", 1), a),
        t => t,
    };
    alias_args(name, &mut a);
    (name.to_string(), a)
}

/// Files longer than this are read from the failing line, when a check points into them.
const WINDOW_OVER: usize = 300;

/// The line the run's last failed check points at in `rel`, for a file long
/// enough that reading it whole would bury the error.
fn failing_line(run: &Run, root: &str, rel: &str) -> Option<usize> {
    let failure = run.board.lock().unwrap().last_failure.clone()?;
    let rel = rel.trim().trim_start_matches("./").replace('\\', "/");
    let line = crate::failure::line_in(root, &failure, &rel)?;
    let p = resolve(root, &rel).ok()?;
    let lines = std::fs::read_to_string(p).ok()?.lines().count();
    (lines > WINDOW_OVER).then_some(line)
}

/// Small models name arguments the way other agents do (file_path, query,
/// old_string...). Each is moved to the name the tool expects, unless that
/// one is already set.
fn alias_args(tool: &str, a: &mut Map<String, Value>) {
    let mv = |a: &mut Map<String, Value>, from: &str, to: &str| {
        if !a.contains_key(to) {
            if let Some(v) = a.remove(from) {
                a.insert(to.to_string(), v);
            }
        }
    };
    if matches!(tool, "read" | "edit" | "write" | "grep" | "glob") {
        for k in ["file_path", "filePath", "filepath", "file", "filename", "path_", "dir", "directory", "folder"] {
            mv(a, k, "path");
        }
    }
    match tool {
        "grep" => {
            for k in ["query", "regex", "search", "text", "term", "keyword", "string", "pattern_", "q", "expr", "needle"] {
                mv(a, k, "pattern");
            }
            for k in ["glob", "includes", "file_pattern", "filePattern", "files"] {
                mv(a, k, "include");
            }
            mv(a, "case_sensitive", "caseSensitive");
            mv(a, "ignore_case", "ignoreCase");
            if let Some(v) = a.remove("ignoreCase") {
                let on = v.as_bool().unwrap_or_else(|| v.as_str() == Some("true"));
                a.entry("caseSensitive").or_insert(json!(!on));
            }
            mv(a, "max_results", "limit");
        }
        "glob" => {
            for k in ["glob", "query", "name", "pattern_"] {
                mv(a, k, "pattern");
            }
        }
        "read" => {
            for k in ["start_line", "startLine", "line_start", "from", "line", "start"] {
                mv(a, k, "offset");
            }
            let end = ["end_line", "endLine", "line_end", "to", "end"].iter().find_map(|k| a.remove(*k)).and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())));
            if let (Some(e), false) = (end, a.contains_key("limit")) {
                let s = a.get("offset").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))).unwrap_or(1);
                a.insert("limit".into(), json!(e.saturating_sub(s) + 1));
            }
            mv(a, "lines", "limit");
        }
        "edit" => {
            for k in ["old_string", "old_str", "oldText", "old_text", "old", "find", "search", "before", "original"] {
                mv(a, k, "oldString");
            }
            for k in ["new_string", "new_str", "newText", "new_text", "new", "replace", "replacement", "after", "updated"] {
                mv(a, k, "newString");
            }
            mv(a, "replace_all", "replaceAll");
        }
        "write" => {
            for k in ["text", "contents", "data", "body", "code", "file_text"] {
                mv(a, k, "content");
            }
        }
        "shell" => {
            for k in ["cmd", "command_line", "script", "run"] {
                mv(a, k, "command");
            }
        }
        _ => {}
    }
}

/// Run a tool. Returns (ok, result text). `caller` is the model making the
/// call (a subagent lets go of it while it works).
pub async fn call(engine: &crate::engine::Engine, run: &Arc<Run>, mcp: &[Arc<McpClient>], tool: &str, args: &Map<String, Value>, caller: Option<&str>) -> (bool, String) {
    let (tool, args) = canonical(tool, args);
    let args = &args;
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let n = |k: &str| args.get(k).and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|x| x.trim().parse().ok())));
    let b = |k: &str| args.get(k).and_then(|v| v.as_bool().or_else(|| v.as_str().map(|x| x == "true")));
    let root = run.sandbox.root();
    // Searches and commands start in the task's folder, when it has one.
    let home = run.scope.first().cloned().unwrap_or_default();
    let or_home = |p: String| if p.trim().is_empty() { home.clone() } else { p };
    let r: Result<String, String> = match tool.as_str() {
        "read" => match (n("offset"), n("limit"), failing_line(run, &root, &s("path"))) {
            // A long file with a failing check pointing into it: start at the error.
            (None, None, Some(line)) => {
                let from = line.saturating_sub(40).max(1) as u64;
                read(&root, &s("path"), Some(from), Some(120)).map(|t| format!("The last check failed at line {line} of this file, so this shows the lines around it. Read with offset 1 for the top of the file.\n{t}"))
            }
            (o, l, _) => read(&root, &s("path"), o, l),
        },
        "glob" => {
            let (r, p, d, l) = (root.clone(), s("pattern"), or_home(s("path")), n("limit").unwrap_or(100) as usize);
            tokio::task::spawn_blocking(move || glob(&r, &p, &d, l)).await.unwrap_or_else(|e| Err(e.to_string()))
        }
        "grep" if s("pattern").is_empty() => Err(format!(
            "Give a pattern to search for in \"pattern\", like {{\"pattern\": \"fn main\", \"path\": \"src\"}}.{}",
            if args.is_empty() { " You sent no arguments.".to_string() } else { format!(" You sent: {}.", args.keys().cloned().collect::<Vec<_>>().join(", ")) }
        )),
        "grep" => {
            let o = GrepOpts { pattern: s("pattern"), path: or_home(s("path")), include: s("include"), literal: b("literal").unwrap_or(false), case_sensitive: b("caseSensitive").unwrap_or(true), limit: n("limit").unwrap_or(100) as usize };
            let r = root.clone();
            tokio::task::spawn_blocking(move || grep(&r, &o)).await.unwrap_or_else(|e| Err(e.to_string()))
        }
        "find_symbol" => {
            let cache = engine.cfg.read().unwrap().state_dir().join("index");
            let (r, name) = (root.clone(), s("name"));
            Ok(tokio::task::spawn_blocking(move || crate::symbols::find_symbol(&r, Some(&cache), &name)).await.unwrap_or_default())
        }
        "find_code" => Ok(crate::search::find_text(engine, &root, &s("query")).await),
        "subagent" => Box::pin(crate::helpers::ask(engine, run, caller, args)).await.map_err(|e| e.to_string()),
        "make_image" | "make_video" => match resolve(&root, &s("path")) {
            Err(e) => Err(e),
            // A folder-scoped task saves only inside its folder.
            Ok(out) if !crate::folders::allows(&run.scope, &rel_of(&root, &out.to_string_lossy())) => Err(crate::folders::refusal(&run.scope, &s("path"))),
            Ok(out) => {
                let num = |k: &str| args.get(k).and_then(Value::as_f64);
                let ask = crate::media::Ask {
                    prompt: s("prompt"),
                    quality: Some(s("quality")).filter(|q| q == "fast" || q == "quality"),
                    width: num("width").map(|w| w as u32),
                    height: num("height").map(|h| h as u32),
                    seconds: num("seconds"),
                    seed: None,
                };
                let kind = if tool == "make_image" { "image" } else { "video" };
                crate::media::make(engine, &run.id, caller, kind, &ask, &out).await.map_err(|e| e.to_string())
            }
        },
        "web_read" => match crate::web::read(engine, &run.id, caller, &s("url"), &s("question")).await {
            Err(e) => Err(e.to_string()),
            Ok((answer, text)) => {
                let worker = run.agent.as_deref().filter(|a| crate::workers::is_worker(engine, a));
                match s("save").trim() {
                    "" => Ok(answer),
                    p if p.starts_with("desk/") => match worker {
                        Some(w) => crate::workers::desk_save(engine, w, p, &format!("Source: {}\n\n{text}", s("url"))).map(|m| format!("{answer}\n\n{m}")).map_err(|e| e.to_string()),
                        None => Err("Only workers have a desk. Save it as a project file instead.".into()),
                    },
                    p => match resolve(&root, p) {
                        Err(e) => Err(e),
                        Ok(out) if !crate::folders::allows(&run.scope, &rel_of(&root, &out.to_string_lossy())) => Err(crate::folders::refusal(&run.scope, p)),
                        Ok(out) => {
                            if let Some(d) = out.parent() {
                                let _ = std::fs::create_dir_all(d);
                            }
                            std::fs::write(&out, format!("Source: {}\n\n{text}", s("url"))).map(|_| format!("{answer}\n\nSaved the page text to {p}.")).map_err(|e| e.to_string())
                        }
                    },
                }
            }
        },
        "web_search" => crate::web::search(engine, &s("query")).await.map_err(|e| e.to_string()),
        "desk" => match run.agent.as_deref().filter(|a| crate::workers::is_worker(engine, a)) {
            Some(w) => crate::workers::desk_tool(engine, w, &s("action"), &s("path"), &s("content")).map_err(|e| e.to_string()),
            None => Err("Only workers have a desk.".into()),
        },
        "remember" => match run.agent.as_deref().filter(|a| crate::workers::is_worker(engine, a)) {
            Some(w) => crate::workers::remember(engine, w, &s("note"), "self").map_err(|e| e.to_string()),
            None => Err("Only workers have a memory. Say it in your answer instead.".into()),
        },
        "speak" | "make_music" | "make_sound" | "mix_audio" => match resolve(&root, &s("path")) {
            Err(e) => Err(e),
            Ok(out) if !crate::folders::allows(&run.scope, &rel_of(&root, &out.to_string_lossy())) => Err(crate::folders::refusal(&run.scope, &s("path"))),
            Ok(out) => {
                let seed = args.get("seed").and_then(Value::as_i64);
                match tool.as_str() {
                    "speak" => match Some(s("like")).filter(|l| !l.is_empty()).map(|l| resolve(&root, &l)).transpose() {
                        Err(e) => Err(e),
                        Ok(like) => {
                            let sp = crate::audio::Speak { text: s("text"), voice: s("voice"), like, like_text: s("like_text"), language: s("language"), speaker: s("speaker") };
                            crate::audio::speak(engine, &run.id, caller, &sp, &out).await.map_err(|e| e.to_string())
                        }
                    },
                    "make_music" => {
                        let m = crate::audio::Music { prompt: s("prompt"), lyrics: s("lyrics"), seconds: n("seconds").unwrap_or(60) as u32, seed };
                        crate::audio::music(engine, &run.id, caller, &m, &out).await.map_err(|e| e.to_string())
                    }
                    "make_sound" => crate::audio::sound(engine, &run.id, &s("kind"), seed.map(|x| x as u32), &out).map_err(|e| e.to_string()),
                    _ => match (resolve(&root, &s("video")), resolve(&root, &s("audio"))) {
                        (Err(e), _) | (_, Err(e)) => Err(e),
                        (Ok(v), Ok(a)) => crate::audio::mix(&v, &a, &out, args.get("volume").and_then(Value::as_f64).unwrap_or(1.0), b("keep").unwrap_or(false)).await.map_err(|e| e.to_string()),
                    },
                }
            }
        },
        "promo" => match (resolve(&root, &s("path")), [s("photo"), s("logo")].map(|f| if f.is_empty() { Ok(None) } else { resolve(&root, &f).map(Some) })) {
            (Err(e), _) | (_, [Err(e), _]) | (_, [_, Err(e)]) => Err(e),
            (Ok(out), _) if !crate::folders::allows(&run.scope, &rel_of(&root, &out.to_string_lossy())) => Err(crate::folders::refusal(&run.scope, &s("path"))),
            (Ok(out), [Ok(photo), Ok(logo)]) => {
                let p = crate::art::Promo {
                    kind: s("kind"),
                    title: s("title"),
                    subtitle: s("subtitle"),
                    cta: s("cta"),
                    logo,
                    font: s("font"),
                    paint: crate::art::Paint { style: s("style"), seed: args.get("seed").and_then(Value::as_u64).map(|n| n as u32), photo, ..Default::default() },
                };
                crate::art::promo(engine, &run.id, &p, &out).await.map_err(|e| e.to_string())
            }
        },
        "paint" | "paint_video" => match resolve(&root, &s("path")) {
            Err(e) => Err(e),
            Ok(out) if !crate::folders::allows(&run.scope, &rel_of(&root, &out.to_string_lossy())) => Err(crate::folders::refusal(&run.scope, &s("path"))),
            Ok(out) => {
                let photo = match s("photo").as_str() {
                    "" => Ok(None),
                    p => resolve(&root, p).map(Some),
                };
                match photo {
                    Err(e) => Err(e),
                    Ok(photo) => {
                        let p = crate::art::Paint {
                            style: s("style"),
                            seed: args.get("seed").and_then(Value::as_u64).map(|n| n as u32),
                            photo,
                            seconds: args.get("seconds").and_then(Value::as_u64).map(|n| n as u32),
                            shape: Some(s("shape")).filter(|x| !x.is_empty()),
                            sound: args.get("sound").and_then(Value::as_bool).unwrap_or(false),
                            border: args.get("border").and_then(Value::as_bool),
                        };
                        if tool == "paint" { crate::art::paint(engine, &run.id, &p, &out).await } else { crate::art::process_video(engine, &run.id, &p, &out).await }.map_err(|e| e.to_string())
                    }
                }
            }
        },
        "see" => match resolve(&root, &s("path")) {
            Err(e) => Err(e),
            Ok(p) => crate::media::see(engine, run, caller, &p, &s("question")).await.map_err(|e| e.to_string()),
        },
        "todowrite" => Ok(todowrite(engine, run, args)),
        "skill" => {
            let r = crate::skills::load(engine, &s("name"), &s("file")).map_err(|e| e.to_string());
            if r.is_ok() {
                engine.bus.emit(json!({"type": "skill", "runId": run.id, "name": s("name"), "file": s("file")}));
            }
            r
        }
        "lookup" => {
            let what = Some(s("what")).filter(|w| !w.is_empty()).unwrap_or_else(|| "definition".into());
            let line = n("line").map(|l| l as usize);
            match crate::lsp::lookup(Path::new(&root), &s("path"), &s("symbol"), line, &what).await {
                Ok(t) => Ok(t),
                // No server for this language (or it failed): the tree-sitter index still knows names.
                Err(e) => {
                    let cache = engine.cfg.read().unwrap().state_dir().join("index");
                    let (r, name) = (root.clone(), s("symbol"));
                    let found = tokio::task::spawn_blocking(move || crate::symbols::find_symbol(&r, Some(&cache), &name)).await.unwrap_or_default();
                    Ok(format!("(No language server answered: {e}. From the code index instead.)\n{found}"))
                }
            }
        }
        "docs" => {
            let (ws, state) = {
                let c = engine.cfg.read().unwrap();
                (c.workspace.clone(), c.state_dir())
            };
            let (p, q) = (s("package"), s("query"));
            Ok(tokio::task::spawn_blocking(move || crate::docs::search(&ws, &state, &p, &q)).await.unwrap_or_default())
        }
        "browser" => crate::browser::tool(crate::browser::browser_path(engine), &root, args).await.map_err(|e| e.to_string()),
        "write" | "edit" if !run.scope.is_empty() && !crate::folders::allows(&run.scope, &resolve(&root, &s("path")).map(|p| rel_of(&root, &p.to_string_lossy())).unwrap_or_else(|_| s("path"))) => Err(crate::folders::refusal(&run.scope, &s("path"))),
        "write" | "edit" => {
            let r = if tool == "write" { write_file(&root, &s("path"), &s("content")) } else { edit(&root, &s("path"), &s("oldString"), &s("newString"), b("replaceAll").unwrap_or(false)) };
            match r {
                Ok(mut msg) => {
                    let path = s("path");
                    if let Some(h) = crate::hooks::after_edit(engine, run, &path).await {
                        msg.push_str(&format!("\n\n{h}"));
                    }
                    if let Some(d) = crate::diagnostics::check(engine, run, &path).await {
                        msg.push_str(&format!("\n\n{d}"));
                    }
                    Ok(msg)
                }
                Err(e) => Err(e),
            }
        }
        "shell" => match crate::hooks::before_command(engine, run, &s("command")).await {
            Some(blocked) => Err(blocked),
            None => {
                let dir = or_home(s("workdir"));
                match if dir.is_empty() { Ok(()) } else { resolve(&root, &dir).map(|_| ()) } {
                    Err(e) => Err(e),
                    Ok(()) => {
                        let secs = (n("timeout").unwrap_or(120_000) / 1000).clamp(1, 600);
                        let before = if run.scope.is_empty() { Default::default() } else { crate::folders::snapshot(&root).await };
                        // The task's terminal tab shows the agent's commands as they run.
                        engine.bus.emit(json!({"type": "agentShell", "runId": run.id, "command": s("command"), "dir": dir}));
                        let began = std::time::Instant::now();
                        let mut out = run_command(run, &s("command"), &dir, secs).await;
                        engine.bus.emit(json!({"type": "agentShell", "runId": run.id, "output": out.chars().take(20_000).collect::<String>(), "seconds": began.elapsed().as_secs()}));
                        let undone = crate::folders::undo_outside(&root, &run.scope, &before).await;
                        if !undone.is_empty() {
                            out.push_str(&format!("\n\nUndone, because they're outside this task's folder ({}): {}.", crate::folders::describe(&run.scope), undone.join(", ")));
                        }
                        Ok(out)
                    }
                }
            }
        },
        "note" => Ok(run.board.lock().unwrap().note(&s("text"))),
        "finish" => Ok("ok".into()),
        _ => match mcp.iter().find(|c| tool.starts_with(&format!("{}.", c.name))) {
            Some(c) => c.call(&tool[c.name.len() + 1..], args).await.map_err(|e| e.to_string()),
            None => Err(format!("There's no tool called {tool}. The tools are: {}.", BUILTIN.iter().map(|d| d.name).collect::<Vec<_>>().join(", "))),
        },
    };
    match r {
        // read pages itself (by lines and size), so its pages aren't cut again.
        Ok(t) => (true, if tool == "read" { t } else { clip(t) }),
        Err(e) => (false, e),
    }
}

fn clip(s: String) -> String {
    if s.len() <= MAX_RESULT {
        return s;
    }
    let mut cut = MAX_RESULT;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n[cut at {MAX_RESULT} characters]", &s[..cut])
}

/// Resolve a project-relative path, refusing anything outside the project or in .git.
pub fn resolve(root: &str, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.replace('\\', "/");
    let mut parts: Vec<&str> = vec![];
    for p in rel.trim_start_matches('/').split('/') {
        match p {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(format!("\"{rel}\" points outside the project."));
                }
            }
            x => parts.push(x),
        }
    }
    if parts.first() == Some(&".git") {
        return Err("The .git folder is off limits.".into());
    }
    let mut p = PathBuf::from(root);
    for x in parts {
        p.push(x);
    }
    Ok(p)
}

/// All project files (absolute paths), skipping VCS, state and build folders.
pub fn project_files(dir: &Path) -> Vec<String> {
    const SKIP: [&str; 10] = [".git", ".ocadox", "node_modules", "vendor", "dist", "build", "target", ".venv", "__pycache__", ".idea"];
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            match e.file_type() {
                Ok(t) if t.is_dir() => {
                    if !SKIP.contains(&name.as_str()) {
                        stack.push(p);
                    }
                }
                Ok(t) if t.is_file() => out.push(p.to_string_lossy().into_owned()),
                _ => {}
            }
        }
        if out.len() > 20_000 {
            break;
        }
    }
    out.sort();
    out
}

/// `p` relative to `root`, always with forward slashes.
pub fn rel_of(root: &str, p: &str) -> String {
    Path::new(p).strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| p.to_string())
}

fn write_file(root: &str, rel: &str, content: &str) -> Result<String, String> {
    let p = resolve(root, rel)?;
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let existed = p.exists();
    std::fs::write(&p, content).map_err(|e| e.to_string())?;
    Ok(format!("{} {rel} ({} lines).", if existed { "Overwrote" } else { "Created" }, content.lines().count().max(1)))
}

const READ_LIMIT: u64 = 2000;
// Local models have small windows, so a page is about 20 KB.
const READ_BYTES: usize = 20_000;
const LINE_CHARS: usize = 2000;

/// `read`: numbered lines of a file, or a folder's entries.
fn read(root: &str, rel: &str, offset: Option<u64>, limit: Option<u64>) -> Result<String, String> {
    let rel = if rel.trim().is_empty() { "." } else { rel.trim() };
    let p = resolve(root, rel)?;
    let start = offset.unwrap_or(1).max(1) as usize;
    let limit = limit.unwrap_or(READ_LIMIT).clamp(1, READ_LIMIT) as usize;
    if p.is_dir() {
        let mut entries: Vec<String> = std::fs::read_dir(&p)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if e.path().is_dir() {
                    format!("{name}/")
                } else {
                    name
                }
            })
            .filter(|n| n != ".git/")
            .collect();
        entries.sort();
        let total = entries.len();
        let page: Vec<String> = entries.into_iter().skip(start - 1).take(limit).collect();
        let mut out = vec![if page.is_empty() { format!("Read directory {rel}, 0 entries") } else { format!("Read directory {rel}, entries {start}-{}", start + page.len() - 1) }];
        out.extend(page.iter().cloned());
        if start - 1 + page.len() < total {
            out.push(format!("[More entries. Continue reading with offset: {}]", start + page.len()));
        }
        return Ok(out.join("\n"));
    }
    let ext = rel.rsplit('.').next().unwrap_or("").to_lowercase();
    if ["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico", "pdf"].contains(&ext.as_str()) {
        return Ok(format!("{rel} is an image or PDF. To see it, ask the vision teammate: subagent with agent \"vision\" and files [\"{rel}\"]."));
    }
    let bytes = std::fs::read(&p).map_err(|_| format!("File not found: {rel}"))?;
    if bytes.iter().take(8000).any(|b| *b == 0) {
        return Err(format!("{rel} is a binary file."));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.split('\n').collect();
    let total = if text.ends_with('\n') { lines.len() - 1 } else { lines.len() };
    if total == 0 {
        return Ok(format!("Read file {rel}, 0 lines (empty)"));
    }
    if start > total {
        return Ok(format!("Read file {rel}: offset {start} is past the end; the file has {total} lines."));
    }
    let mut out = vec![];
    let mut used = 0;
    let mut last = start - 1;
    for (i, line) in lines.iter().enumerate().skip(start - 1).take(limit) {
        if i >= total {
            break;
        }
        let line = line.trim_end_matches('\r');
        let shown: String = if line.chars().count() > LINE_CHARS { format!("{}… [line is {} characters; cut]", line.chars().take(LINE_CHARS).collect::<String>(), line.chars().count()) } else { line.to_string() };
        used += shown.len() + 8;
        if used > READ_BYTES && !out.is_empty() {
            break;
        }
        out.push(format!("{}: {shown}", i + 1));
        last = i + 1;
    }
    let mut head = vec![format!("Read file {rel}, lines {start}-{last} of {total}")];
    head.extend(out);
    if last < total {
        head.push(format!("[Output truncated. Continue reading with offset: {}]", last + 1));
    }
    Ok(head.join("\n"))
}

fn glob_matcher(pattern: &str) -> Result<globset::GlobMatcher, String> {
    // A pattern without a slash matches file names anywhere, the way people expect.
    let p = if pattern.contains('/') { pattern.to_string() } else { format!("**/{pattern}") };
    globset::GlobBuilder::new(&p).literal_separator(true).build().map(|g| g.compile_matcher()).map_err(|e| format!("Invalid glob pattern {pattern}: {e}"))
}

/// `glob`: files matching a pattern, newest first.
fn glob(root: &str, pattern: &str, rel: &str, limit: usize) -> Result<String, String> {
    if pattern.trim().is_empty() {
        return Err("Give a pattern, like \"**/*.py\".".into());
    }
    let dir = resolve(root, if rel.trim().is_empty() { "." } else { rel })?;
    let m = glob_matcher(pattern.trim().trim_start_matches("./"))?;
    let base = dir.to_string_lossy().into_owned();
    let mut hits: Vec<(std::time::SystemTime, String)> = project_files(&dir)
        .into_iter()
        .filter(|f| m.is_match(rel_of(&base, f)))
        .map(|f| (std::fs::metadata(&f).and_then(|x| x.modified()).unwrap_or(std::time::UNIX_EPOCH), rel_of(root, &f)))
        .collect();
    if hits.is_empty() {
        return Ok(format!("No files match {pattern}."));
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let total = hits.len();
    let limit = limit.clamp(1, 1000);
    let mut out: Vec<String> = hits.into_iter().take(limit).map(|h| h.1).collect();
    if total > limit {
        out.push(format!("(Showing the newest {limit} of {total}. Use a more specific path or pattern.)"));
    }
    Ok(out.join("\n"))
}

struct GrepOpts {
    pattern: String,
    path: String,
    include: String,
    literal: bool,
    case_sensitive: bool,
    limit: usize,
}

/// `grep`: matching lines as path:line: text.
fn grep(root: &str, o: &GrepOpts) -> Result<String, String> {
    if o.pattern.is_empty() {
        return Err("Give a pattern to search for.".into());
    }
    let pat = if o.literal { regex::escape(&o.pattern) } else { o.pattern.clone() };
    let re = regex::RegexBuilder::new(&pat).case_insensitive(!o.case_sensitive).size_limit(1 << 22).build().map_err(|e| format!("Invalid regex pattern: {e}. Set literal to true to search for exact text."))?;
    let target = resolve(root, if o.path.trim().is_empty() { "." } else { &o.path })?;
    let files = if target.is_file() { vec![target.to_string_lossy().into_owned()] } else { project_files(&target) };
    let inc = if o.include.trim().is_empty() { None } else { Some(glob_matcher(o.include.trim())?) };
    let limit = o.limit.clamp(1, 1000);
    let mut hits = vec![];
    let mut more = false;
    'files: for f in files {
        let rel = rel_of(root, &f);
        if let Some(m) = &inc {
            if !m.is_match(&rel) {
                continue;
            }
        }
        let Ok(bytes) = std::fs::read(&f) else { continue };
        if bytes.len() > 4_000_000 || bytes.iter().take(8000).any(|b| *b == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for (i, line) in text.lines().enumerate() {
            if re.is_match(line) {
                if hits.len() >= limit {
                    more = true;
                    break 'files;
                }
                let l = line.trim_end();
                let l: String = if l.chars().count() > 300 { format!("{}…", l.chars().take(300).collect::<String>()) } else { l.to_string() };
                hits.push(format!("{rel}:{}: {l}", i + 1));
            }
        }
    }
    if hits.is_empty() {
        return Ok(format!("No matches for {}.", o.pattern));
    }
    if more {
        hits.push(format!("(Showing the first {limit} matches. Narrow it with path or include.)"));
    }
    Ok(hits.join("\n"))
}

/// The edit tool's forgiving comparison: curly quotes, dash and space variants count as the plain ones.
fn norm_char(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
        c => c,
    }
}

fn norm(s: &str) -> String {
    s.chars().map(norm_char).collect()
}

/// Byte ranges where `needle` occurs in `hay`, comparing normalized characters.
fn find_normalized(hay: &str, needle: &str) -> Vec<(usize, usize)> {
    let h: Vec<(usize, char)> = hay.char_indices().map(|(i, c)| (i, norm_char(c))).collect();
    let n: Vec<char> = needle.chars().map(norm_char).collect();
    let mut out = vec![];
    if n.is_empty() || n.len() > h.len() {
        return out;
    }
    let mut i = 0;
    while i + n.len() <= h.len() {
        if h[i..i + n.len()].iter().map(|x| x.1).eq(n.iter().copied()) {
            let end = h.get(i + n.len()).map(|x| x.0).unwrap_or(hay.len());
            out.push((h[i].0, end));
            i += n.len();
        } else {
            i += 1;
        }
    }
    out
}

/// Ranges matching `needle` line by line, ignoring trailing spaces and \r.
fn find_lines(hay: &str, needle: &str) -> Vec<(usize, usize)> {
    let want: Vec<String> = needle.trim_end_matches('\n').split('\n').map(|l| norm(l.trim_end())).collect();
    let mut starts = vec![];
    let mut pos = 0;
    for l in hay.split_inclusive('\n') {
        starts.push((pos, l));
        pos += l.len();
    }
    let mut out = vec![];
    let mut i = 0;
    while i + want.len() <= starts.len() {
        if (0..want.len()).all(|k| norm(starts[i + k].1.trim_end()) == want[k]) {
            let last = starts[i + want.len() - 1];
            let content_end = last.0 + last.1.trim_end_matches(['\n', '\r']).len();
            let end = if needle.ends_with('\n') { last.0 + last.1.len() } else { content_end };
            out.push((starts[i].0, end));
            i += want.len();
        } else {
            i += 1;
        }
    }
    out
}

fn leading(l: &str) -> String {
    l.chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

/// Ranges matching `needle` line by line with all spacing at both ends of each
/// line ignored, and the indentation of the first matched line. Blank lines
/// in the needle must line up with blank lines in the file.
fn find_indent(hay: &str, needle: &str) -> (Vec<(usize, usize)>, String) {
    let want: Vec<String> = needle.trim_matches('\n').split('\n').map(|l| norm(l.trim())).collect();
    if want.iter().all(|w| w.is_empty()) {
        return (vec![], String::new());
    }
    let mut starts = vec![];
    let mut pos = 0;
    for l in hay.split_inclusive('\n') {
        starts.push((pos, l));
        pos += l.len();
    }
    let mut out = vec![];
    let mut indent = None;
    let mut i = 0;
    while i + want.len() <= starts.len() {
        if (0..want.len()).all(|k| norm(starts[i + k].1.trim()) == want[k]) {
            let first = starts[i];
            let last = starts[i + want.len() - 1];
            let content_end = last.0 + last.1.trim_end_matches(['\n', '\r']).len();
            // Replace from the start of the first line, indentation included.
            out.push((first.0, content_end));
            indent.get_or_insert_with(|| (0..want.len()).map(|k| starts[i + k].1).find(|l| !l.trim().is_empty()).map(leading).unwrap_or_default());
            i += want.len();
        } else {
            i += 1;
        }
    }
    (out, indent.unwrap_or_default())
}

/// `text` written with `from` as its base indentation, moved to `to`.
fn reindent(text: &str, from: &str, to: &str) -> String {
    text.split('\n')
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else if let Some(rest) = l.strip_prefix(from) {
                format!("{to}{rest}")
            } else {
                format!("{to}{}", l.trim_start())
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `edit`: replace exact text, forgiving the usual small-model slips.
fn edit(root: &str, rel: &str, old: &str, new: &str, all: bool) -> Result<String, String> {
    let p = resolve(root, rel)?;
    if old.is_empty() {
        return Err("oldString can't be empty. Use write to create or overwrite a file.".into());
    }
    if old == new {
        return Err("No changes to apply: oldString and newString are the same.".into());
    }
    let src = std::fs::read_to_string(&p).map_err(|_| format!("File not found: {rel}. Use write to create it."))?;
    let crlf = src.contains("\r\n");
    // Models sometimes copy read's line numbers in; take them out if every line has one.
    let numbered = regex::Regex::new(r"^\s*\d+: ").ok();
    let unnumber = |t: &str| -> Option<String> {
        let re = numbered.as_ref()?;
        let lines: Vec<&str> = t.split('\n').collect();
        lines.iter().all(|l| l.is_empty() || re.is_match(l)).then(|| lines.iter().map(|l| re.replace(l, "").to_string()).collect::<Vec<_>>().join("\n"))
    };
    let mut tries: Vec<(String, String)> = vec![(old.to_string(), new.to_string())];
    if let Some(o) = unnumber(old) {
        tries.push((o, unnumber(new).unwrap_or_else(|| new.to_string())));
    }
    let mut found: Vec<(usize, usize)> = vec![];
    let mut new_text = new.to_string();
    for (o, n) in &tries {
        let exact: Vec<(usize, usize)> = src.match_indices(o.as_str()).map(|(i, m)| (i, i + m.len())).collect();
        let ranges = if !exact.is_empty() {
            exact
        } else {
            let o_crlf = if crlf { o.replace("\r\n", "\n").replace('\n', "\r\n") } else { o.clone() };
            let c: Vec<(usize, usize)> = src.match_indices(o_crlf.as_str()).map(|(i, m)| (i, i + m.len())).collect();
            if !c.is_empty() {
                c
            } else {
                let f = find_normalized(&src, o);
                if !f.is_empty() {
                    f
                } else {
                    find_lines(&src, o)
                }
            }
        };
        if !ranges.is_empty() {
            found = ranges;
            new_text = n.clone();
            break;
        }
    }
    if found.is_empty() {
        // Last try: the lines match but the indentation doesn't. Then newString
        // is moved to the file's indentation, so the result still lines up.
        for (o, n) in &tries {
            let (ranges, file_indent) = find_indent(&src, o);
            if !ranges.is_empty() {
                let model_indent = o.lines().find(|l| !l.trim().is_empty()).map(leading).unwrap_or_default();
                new_text = reindent(n, &model_indent, &file_indent);
                found = ranges;
                break;
            }
        }
    }
    if found.is_empty() {
        return Err(format!("Could not find oldString in {rel}. It must match the file exactly, including indentation.{}", miss_hint(&src, old, new)));
    }
    if found.len() > 1 && !all {
        return Err(format!("Found {} matches for oldString in {rel}, but it must match exactly once. Add more surrounding lines to make it unique, or set replaceAll to true.", found.len()));
    }
    // Keep the file's line endings.
    let replacement = if crlf { new_text.replace("\r\n", "\n").replace('\n', "\r\n") } else { new_text.replace("\r\n", "\n") };
    let mut out = String::with_capacity(src.len() + replacement.len());
    let mut last = 0;
    for (a, b) in &found {
        out.push_str(&src[last..*a]);
        out.push_str(&replacement);
        last = *b;
    }
    out.push_str(&src[last..]);
    std::fs::write(&p, out).map_err(|e| e.to_string())?;
    Ok(if found.len() > 1 { format!("Edited {rel}: replaced {} occurrences.", found.len()) } else { format!("Edited {rel}.") })
}

/// For a missed edit: maybe it's already applied, else the nearest lines, numbered like read.
fn miss_hint(src: &str, old: &str, new: &str) -> String {
    let squash = |s: &str| norm(s).split_whitespace().collect::<String>();
    if new.trim().len() >= 20 && squash(src).contains(&squash(new)) {
        return "\n\nnewString is already in the file, so this edit may already be applied.".into();
    }
    let lines: Vec<&str> = src.lines().collect();
    let wanted = old.lines().map(squash).filter(|l| l.chars().any(char::is_alphanumeric)).count();
    if wanted == 0 {
        return String::new();
    }
    let mut votes: std::collections::HashMap<usize, usize> = Default::default();
    for (k, w) in old.lines().map(squash).enumerate() {
        if !w.chars().any(char::is_alphanumeric) {
            continue;
        }
        for (i, l) in lines.iter().enumerate() {
            if squash(l) == w && i >= k {
                *votes.entry(i - k).or_default() += 1;
            }
        }
    }
    let Some((start, count)) = votes.into_iter().max_by_key(|v| (v.1, std::cmp::Reverse(v.0))) else {
        return String::new();
    };
    if count * 2 < wanted {
        return String::new();
    }
    let shown: Vec<String> = lines.iter().enumerate().skip(start).take(old.lines().count().clamp(1, 12)).map(|(i, l)| format!("{}: {l}", i + 1)).collect();
    format!("\n\nThe closest lines in the file:\n{}", shown.join("\n"))
}

/// `todowrite`: the agent's own to-do list, shown in the app.
fn todowrite(engine: &crate::engine::Engine, run: &Arc<Run>, args: &Map<String, Value>) -> String {
    let todos: Vec<Value> = args
        .get("todos")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    let content = t["content"].as_str()?.trim().to_string();
                    let status = t["status"].as_str().filter(|s| ["pending", "in_progress", "completed", "cancelled"].contains(s)).unwrap_or("pending");
                    (!content.is_empty()).then(|| json!({"content": content, "status": status}))
                })
                .collect()
        })
        .unwrap_or_default();
    run.board.lock().unwrap().todos = todos.clone();
    engine.bus.emit(json!({"type": "todos", "runId": run.id, "todos": todos}));
    if todos.is_empty() {
        return "Todos cleared.".into();
    }
    let count = |st: &str| todos.iter().filter(|t| t["status"] == st).count();
    let now: Vec<&str> = todos.iter().filter(|t| t["status"] == "in_progress").filter_map(|t| t["content"].as_str()).collect();
    format!("{}/{} completed{}", count("completed"), todos.len(), if now.is_empty() { String::new() } else { format!(". In progress: {}", now.join("; ")) })
}

async fn run_command(run: &Run, command: &str, workdir: &str, secs: u64) -> String {
    let (r, denied) = run.sandbox.command_in(command, workdir, secs, false).await;
    if denied {
        return "The user denied this command. Try a different approach, or finish and explain what you need.".into();
    }
    let mut out = r.out.trim().to_string();
    if !r.err.trim().is_empty() {
        out.push_str("\n[stderr]\n");
        out.push_str(r.err.trim());
    }
    let tail: String = if out.len() > MAX_RESULT {
        let mut cut = out.len() - MAX_RESULT;
        while !out.is_char_boundary(cut) {
            cut += 1;
        }
        format!("…{}", &out[cut..])
    } else {
        out
    };
    format!("Exit code {}{}\n{tail}", r.code, if r.timed_out { format!(" (stopped after {secs}s)") } else { String::new() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(files: &[(&str, &str)]) -> String {
        let d = std::env::temp_dir().join(format!("ocadox-tools-{:08x}", rand::random::<u32>()));
        for (p, t) in files {
            let f = d.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        }
        d.to_string_lossy().into_owned()
    }

    #[test]
    fn read_numbers_and_pages() {
        let body: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        let r = dir(&[("a.txt", &body), ("src/b.rs", "x")]);
        let out = read(&r, "a.txt", Some(5), Some(3)).unwrap();
        assert!(out.starts_with("Read file a.txt, lines 5-7 of 30"), "{out}");
        assert!(out.contains("5: line 5") && out.contains("7: line 7") && !out.contains("8: line 8"));
        assert!(out.contains("Continue reading with offset: 8"));
        assert!(read(&r, "a.txt", Some(99), None).unwrap().contains("past the end"));
        let d = read(&r, ".", None, None).unwrap();
        assert!(d.contains("src/") && d.contains("a.txt"), "{d}");
        assert!(read(&r, "missing.txt", None, None).is_err());
    }

    #[test]
    fn edit_forgives_small_model_slips() {
        let r = dir(&[("q.py", "s = \u{201C}hi\u{201D}  \nx = 1\n"), ("w.txt", "a\r\nb\r\nc\r\n"), ("d.txt", "x = 1\ny = 1\n")]);
        // Plain quotes and no trailing spaces still match.
        edit(&r, "q.py", "s = \"hi\"", "s = \"hello\"", false).unwrap();
        assert!(std::fs::read_to_string(format!("{r}/q.py")).unwrap().starts_with("s = \"hello\""));
        // \n against a CRLF file; endings kept.
        edit(&r, "w.txt", "a\nb", "a\nB", false).unwrap();
        assert_eq!(std::fs::read_to_string(format!("{r}/w.txt")).unwrap(), "a\r\nB\r\nc\r\n");
        // Line numbers copied from read are taken out.
        edit(&r, "d.txt", "1: x = 1", "1: x = 2", false).unwrap();
        assert!(std::fs::read_to_string(format!("{r}/d.txt")).unwrap().starts_with("x = 2"));
        // Two matches need replaceAll.
        std::fs::write(format!("{r}/d.txt"), "v = 1\nv = 1\n").unwrap();
        let e = edit(&r, "d.txt", "v = 1", "v = 3", false).unwrap_err();
        assert!(e.contains("Found 2 matches"), "{e}");
        edit(&r, "d.txt", "v = 1", "v = 3", true).unwrap();
        assert_eq!(std::fs::read_to_string(format!("{r}/d.txt")).unwrap(), "v = 3\nv = 3\n");
        // A miss says where the closest lines are.
        std::fs::write(format!("{r}/d.txt"), "fn main() {\n    let total = add(1, 2);\n    print(total);\n}\n").unwrap();
        let e = edit(&r, "d.txt", "let total = add(1,2);\nprint(totl);", "x", false).unwrap_err();
        assert!(e.contains("Could not find oldString"), "{e}");
        let e = edit(&r, "d.txt", "    let total = add(1, 2);\n    print(total );", "x", false).unwrap_err();
        assert!(e.contains("2:     let total = add(1, 2);"), "{e}");
        assert!(edit(&r, "d.txt", "same", "same", false).unwrap_err().contains("same"));
    }

    #[test]
    fn glob_and_grep() {
        let r = dir(&[("src/a.ts", "const login = 1;\n"), ("src/deep/b.tsx", "Login();\n"), ("README.md", "login here\n"), ("node_modules/x.ts", "login\n")]);
        let g = glob(&r, "*.ts", "", 100).unwrap();
        assert!(g.contains("src/a.ts") && !g.contains("node_modules"), "{g}");
        assert!(glob(&r, "src/**/*.tsx", "", 100).unwrap().contains("src/deep/b.tsx"));
        let o = |p: &str, inc: &str, lit: bool, cs: bool| GrepOpts { pattern: p.into(), path: String::new(), include: inc.into(), literal: lit, case_sensitive: cs, limit: 100 };
        let h = grep(&r, &o("login", "*.{ts,tsx}", false, true)).unwrap();
        assert!(h.contains("src/a.ts:1: const login = 1;") && !h.contains("README") && !h.contains("b.tsx"), "{h}");
        assert!(grep(&r, &o("login", "*.tsx", false, false)).unwrap().contains("b.tsx:1:"));
        assert!(grep(&r, &o("login(", "", false, true)).unwrap_err().contains("literal"));
        assert!(grep(&r, &o("Login(", "", true, true)).unwrap().contains("b.tsx"));
    }

    #[test]
    fn old_names_still_work() {
        let mut a = Map::new();
        a.insert("path".into(), json!("x.rs"));
        a.insert("find".into(), json!("a"));
        a.insert("replace".into(), json!("b"));
        let (t, args) = canonical("edit_file", &a);
        assert_eq!(t, "edit");
        assert_eq!(args["oldString"], "a");
        assert_eq!(args["newString"], "b");
        let mut a = Map::new();
        a.insert("start".into(), json!(10));
        a.insert("end".into(), json!(19));
        let (t, args) = canonical("read_file", &a);
        assert_eq!((t.as_str(), args["offset"].as_u64(), args["limit"].as_u64()), ("read", Some(10), Some(10)));
        assert_eq!(canonical("run_command", &Map::new()).0, "shell");
        assert_eq!(canonical("github__create_issue", &Map::new()).0, "github.create_issue");
    }

    #[test]
    fn other_agents_argument_names_work() {
        let args = |pairs: &[(&str, Value)]| pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<Map<String, Value>>();
        let (_, a) = canonical("grep", &args(&[("query", json!("fn main")), ("file_path", json!("src")), ("ignore_case", json!(true))]));
        assert_eq!((a["pattern"].as_str(), a["path"].as_str(), a["caseSensitive"].as_bool()), (Some("fn main"), Some("src"), Some(false)));
        let (_, a) = canonical("edit", &args(&[("file_path", json!("a.rs")), ("old_string", json!("x")), ("new_string", json!("y")), ("replace_all", json!(true))]));
        assert_eq!((a["path"].as_str(), a["oldString"].as_str(), a["newString"].as_str(), a["replaceAll"].as_bool()), (Some("a.rs"), Some("x"), Some("y"), Some(true)));
        let (_, a) = canonical("read", &args(&[("file", json!("a.rs")), ("start_line", json!(750)), ("end_line", json!(780))]));
        assert_eq!((a["offset"].as_u64(), a["limit"].as_u64()), (Some(750), Some(31)));
        // A name that's already right wins over an alias.
        let (_, a) = canonical("grep", &args(&[("pattern", json!("a")), ("query", json!("b"))]));
        assert_eq!(a["pattern"], "a");
        assert_eq!(canonical("shell", &args(&[("cmd", json!("ls"))])).1["command"], "ls");
    }

    #[test]
    fn edit_matches_lines_with_the_wrong_indentation() {
        let r = dir(&[("e.rs", "fn f() {\n    if x {\n        go();\n    }\n}\n")]);
        // Copied without its indentation; the replacement keeps the file's.
        edit(&r, "e.rs", "if x {\n    go();\n}", "if y {\n    go();\n    stop();\n}", false).unwrap();
        assert_eq!(std::fs::read_to_string(format!("{r}/e.rs")).unwrap(), "fn f() {\n    if y {\n        go();\n        stop();\n    }\n}\n");
        // Tabs in the model's copy, spaces in the file.
        edit(&r, "e.rs", "\t\tstop();", "\t\thalt();", false).unwrap();
        assert!(std::fs::read_to_string(format!("{r}/e.rs")).unwrap().contains("\n        halt();\n"));
    }

}
