//! `ocadox` – command line and browser mode.
//!
//!   ocadox setup                      find your GPU, pick models that fit, download them, write the config
//!   ocadox setup power                let the governor set the GPU power cap (asks for admin/root once)
//!   ocadox node [--port=7880] [--bind=tailscale] [--ollama=URL]   lend this computer's GPU to your main Ocadox
//!   ocadox init                       create ocadox.config.json here
//!   ocadox models                     list models with VRAM estimates
//!   ocadox fit <model> [--ctx=N]      will it fit? longest context that fits
//!   ocadox route [skill...]           show which model each kind of step goes to
//!   ocadox bench import <file>        import LocalBench results as skill scores
//!   ocadox pull [--only=a,b] [--yes]  download missing Ollama models
//!   ocadox night [export]             run the night shift now (or just export training data)
//!   ocadox run "task" [--yes] [--plan] [--review]
//!                                   run a task: one agent works until it's done;
//!                                   --plan has the brain plan steps first
//!   ocadox ask "question"             answer a question about the project, change nothing
//!   ocadox issue <n> [--pr]           work on a GitHub issue (and open a PR when done)
//!   ocadox review-pr <n> [--post]     review a pull request (and post the review)
//!   ocadox map [--focus="text"]       the ranked project outline models see
//!   ocadox find "what it does"        search code by meaning;  ocadox symbol <name>: definitions and uses
//!   ocadox learn "lesson"             teach Ocadox a rule for this project (ocadox learn --list)
//!   ocadox serve [--port=7878] [--lan] [--bind=tailscale]  the UI in your browser; --lan for your phone, --bind=tailscale on a VPS
//!   ocadox pair [--port=7879]          the link and QR code for the Ocadox phone app
//!
//! Add --demo to any command to use a simulated GPU and scripted models.

use anyhow::{bail, Result};
mod tui;
use ocadox_core::config::SKILLS;
use ocadox_core::hw::vram;
use ocadox_core::{localbench, Config, Engine};
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

pub const DEMO_CONFIG: &str = include_str!("../../../config/demo.config.json");
const EXAMPLE_CONFIG: &str = include_str!("../../../config/ocadox.config.example.json");
const MODELS_3090: &str = include_str!("../../../config/models.3090.json");

#[derive(Clone)]
struct Args {
    cmd: String,
    pos: Vec<String>,
    flags: HashMap<String, String>,
}

fn args() -> Args {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().unwrap_or_else(|| "help".into());
    let mut pos = vec![];
    let mut flags = HashMap::new();
    for a in it {
        if let Some(f) = a.strip_prefix("--") {
            let (k, v) = f.split_once('=').unwrap_or((f, "true"));
            flags.insert(k.to_string(), v.to_string());
        } else {
            pos.push(a);
        }
    }
    Args { cmd, pos, flags }
}

fn color(code: &str, s: &str) -> String {
    if std::env::var_os("NO_COLOR").is_some() || !std::io::stdout().is_terminal() {
        s.to_string()
    } else {
        format!("\x1b[{code}m{s}\x1b[0m")
    }
}

fn load_cfg(a: &Args) -> Result<Config> {
    let ws = a.flags.get("workspace").map(String::as_str);
    if let Some(w) = ws {
        ocadox_core::oldname::move_project(std::path::Path::new(w));
    }
    if a.flags.contains_key("demo") && !a.flags.contains_key("config") {
        let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
        return Config::from_json(serde_json::from_str(DEMO_CONFIG)?, None, Some(ws.unwrap_or(&cwd)));
    }
    match Config::find(a.flags.get("config").map(String::as_str)) {
        Some(p) => {
            let cfg = Config::load(&p, ws)?;
            // Problems that didn't stop it loading, like a model whose backend is missing.
            for w in &cfg.warnings {
                eprintln!("{}", color("33", &format!("warning: {w}")));
            }
            Ok(cfg)
        }
        // The app and `ocadox setup` can start without one; the setup wizard writes it.
        None if matches!(a.cmd.as_str(), "serve" | "setup") => {
            let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
            Ok(Config::fresh(ws.unwrap_or(&cwd)))
        }
        None => bail!("No ocadox.config.json found. Run `ocadox setup` to pick models for your GPU, or add --demo to try it without models."),
    }
}

#[tokio::main]
async fn main() {
    ocadox_core::askpass::answer_if_asked();
    if let Err(e) = real_main().await {
        eprintln!("{}", color("31", &format!("error: {e}")));
        std::process::exit(1);
    }
}

async fn real_main() -> Result<()> {
    let a = args();
    match a.cmd.as_str() {
        "report" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            let p = ocadox_core::report::write(&engine, a.flags.contains_key("tasks")).await?;
            println!("Wrote {}", p.display());
            println!("{}", color("2", "Keys and tokens are removed, and your task text is left out (add --tasks to include it). Read it before you share it."));
        }
        "benchmark" => {
            if a.pos.first().map(String::as_str) != Some("polyglot") {
                bail!("Usage: ocadox benchmark polyglot [--languages=rust,python] [--limit=N] [--model=id] [--minutes=15] [--fresh]");
            }
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            engine.start();
            engine.monitor.refresh().await;
            engine.refresh_availability().await;
            let root = ocadox_core::benchmark::home();
            if !root.join("python").is_dir() {
                println!("Downloading the 225 exercises to {} (once)…", root.display());
            }
            ocadox_core::benchmark::fetch(&root).await?;
            let tools = ocadox_core::benchmark::toolchains().await;
            let wanted: Vec<String> = match a.flags.get("languages") {
                Some(l) => l.split(',').map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()).collect(),
                None => ocadox_core::benchmark::LANGUAGES.iter().map(|l| l.to_string()).collect(),
            };
            let mut languages = vec![];
            for l in &wanted {
                match tools.get(l) {
                    Some(Ok(())) => languages.push(l.clone()),
                    Some(Err(why)) => println!("{}", color("2", &format!("Skipping {l}: {why}"))),
                    None => println!("{}", color("2", &format!("Skipping {l}: not one of {}", ocadox_core::benchmark::LANGUAGES.join(", ")))),
                }
            }
            if languages.is_empty() {
                bail!("None of those languages can be tested on this computer.");
            }
            let o = ocadox_core::benchmark::Options {
                languages,
                limit: a.flags.get("limit").and_then(|n| n.parse().ok()),
                model: a.flags.get("model").cloned(),
                minutes: a.flags.get("minutes").and_then(|m| m.parse().ok()).unwrap_or(15),
                fresh: a.flags.contains_key("fresh"),
                attempts: a.flags.get("attempts").and_then(|n| n.parse().ok()).unwrap_or(1),
            };
            println!("Aider's polyglot benchmark: {}. Two tries each; the agent never sees the tests. Stop any time; run the same command again to carry on.\n", o.languages.join(", "));
            let report = ocadox_core::benchmark::run(&engine, &root, &o, |r, i, n| {
                let o: Vec<bool> = r["outcomes"].as_array().map(|a| a.iter().map(|x| x == true).collect()).unwrap_or_default();
                let mark = match (o.first(), o.contains(&true)) {
                    (Some(true), _) => color("32", "pass"),
                    (_, true) => color("33", "pass on try 2"),
                    _ => color("31", "fail"),
                };
                println!("  [{i:>3}/{n}] {:<32} {mark}  {}s", r["key"].as_str().unwrap_or(""), r["seconds"]);
                if !o.contains(&true) {
                    if let Some(e) = r["last_error"].as_str().filter(|e| !e.is_empty()).or_else(|| r["error"].as_str()) {
                        println!("  {}", color("2", &format!("{:>40}{e}", "")));
                    }
                }
            })
            .await?;
            println!("\n{}", ocadox_core::benchmark::table(&report["summary"]));
            if report["complete"] == true {
                println!("Compare \"After 2 tries\" with the published polyglot results (aider.chat/docs/leaderboards): same 225 exercises, same two-try rule.");
            } else {
                println!("{}", color("2", "That's part of the benchmark. Only a full run (all 6 languages, no --limit) compares directly with the published scores."));
            }
        }
        "media" => media(&a).await?,
        "audio" => audio(&a).await?,
        "keep" => keep(&a).await?,
        "worker" | "workers" => worker(&a).await?,
        "message" | "messages" => message(&a).await?,
        "web" => web(&a).await?,
        "connect" | "connections" => connect(&a).await?,
        "mcp" => mcp(&a).await?,
        "shortcut" => {
            // A desktop shortcut that opens the terminal app on this folder (or --folder).
            let folder = std::path::PathBuf::from(a.flags.get("folder").cloned().unwrap_or(std::env::current_dir()?.to_string_lossy().into_owned()));
            let folder = folder.canonicalize().unwrap_or(folder);
            let name = a.flags.get("name").cloned().unwrap_or_else(|| format!("Ocadox - {}", folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "project".into())));
            let p = ocadox_core::launch::make_shortcut(&folder, &name, None)?;
            println!("Made {}. Double-click it to open the terminal app on {}.", p.display(), folder.display());
        }
        "book" => book(&a).await?,
        "copy" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, false);
            let show = |r: &serde_json::Value| {
                let files = r["files"].as_array().map(|f| f.len()).unwrap_or(0);
                format!("{} commit(s), {files} file(s) changed.", r["commits"])
            };
            match a.pos.first().map(String::as_str).unwrap_or("") {
                "" => {
                    let before = ocadox_core::copy::info(&engine);
                    let r = ocadox_core::copy::make(&engine).await?;
                    if before["role"] == "main" {
                        println!("This project already has a copy: {}", r["copy"].as_str().unwrap_or(""));
                    } else {
                        println!("{}", color("32", &format!("Made a copy: {}", r["copy"].as_str().unwrap_or(""))));
                    }
                    println!("Work there (cd into it, then ocadox chat or ocadox serve). Run and test it; your main repository isn't touched.");
                    println!("When it works: ocadox copy back (from either folder).");
                }
                "back" => {
                    let r = ocadox_core::copy::back(&engine).await?;
                    println!("{}", color("32", &format!("Brought back into {}: {}", r["main"].as_str().unwrap_or(""), show(&r))));
                    println!("{}", color("2", r["note"].as_str().unwrap_or("")));
                }
                "update" => {
                    let r = ocadox_core::copy::update(&engine).await?;
                    println!("{}", color("32", &format!("The copy now has the main repository's changes: {}", show(&r))));
                }
                "status" => println!("{}", serde_json::to_string_pretty(&ocadox_core::copy::info(&engine))?),
                other => bail!("No `ocadox copy {other}`. Try: ocadox copy, ocadox copy back, ocadox copy update."),
            }
        }
        "skills" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            for k in ocadox_core::skills::list(&engine) {
                println!("  {:<20} {}", color("1", &k.name), k.description);
                let files = k.files();
                println!("  {:<20} {}", "", color("2", &format!("{}{}", k.source, if files.is_empty() { String::new() } else { format!(", {} more file(s)", files.len()) })));
            }
            println!("{}", color("2", "Add one: a folder with a SKILL.md in .ocadox/skills/ (this project) or ~/.ocadox/skills/ (every project). OpenCode and Claude skill folders work too."));
        }
        "agents" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            engine.refresh_availability().await;
            for ag in ocadox_core::agents::list(&engine) {
                let model = ocadox_core::agents::model_for(&engine, &ag, if ag.primary() { "code" } else { "reason" }).unwrap_or_else(|| "no model".into());
                let how = match ag.mode.as_str() {
                    "primary" => "start tasks with it",
                    "subagent" => "other agents call it",
                    _ => "both",
                };
                println!("  {:<14} {}", color("1", &format!("@{}", ag.name)), ag.description);
                println!("  {:<14} {}", "", color("2", &format!("{how}; runs on {model}; {}", if ag.source == "built in" { "built in".to_string() } else { ag.source.clone() })));
            }
            println!("{}", color("2", "Add your own in .ocadox/agents/<name>.md (OpenCode agent files work too)."));
        }
        "lsp" => {
            for l in ocadox_core::lsp::available() {
                match l["server"].as_str() {
                    Some(sv) => println!("  {:<11} {}", l["language"].as_str().unwrap_or(""), color("32", sv)),
                    None => println!("  {:<11} {}", l["language"].as_str().unwrap_or(""), color("2", "none installed (lookups use the code index)")),
                }
            }
        }
        "version" | "--version" | "-V" => println!("ocadox {}", env!("CARGO_PKG_VERSION")),
        "init" => {
            let target = Path::new("ocadox.config.json");
            if target.exists() && !a.flags.contains_key("force") {
                bail!("ocadox.config.json already exists. Use --force to overwrite it.");
            }
            match a.flags.get("preset").map(String::as_str) {
                Some("3090") | Some("24gb") => {
                    std::fs::write(target, MODELS_3090)?;
                    println!("Created ocadox.config.json with the 24 GB lineup (18 models). Next:\n  ocadox models    see which are downloaded\n  ocadox pull      download the missing Ollama ones (about 200 GB for all of them)");
                }
                Some(other) => bail!("Unknown preset {other}. Available: 3090"),
                None => {
                    std::fs::write(target, EXAMPLE_CONFIG)?;
                    println!("Created ocadox.config.json. Edit the backends and models to match what you run, then try `ocadox models`.\nFor a big ready-made lineup on a 24 GB card, use `ocadox init --preset=3090 --force`.");
                }
            }
        }
        "models" => {
            let cfg = load_cfg(&a)?;
            let budget = cfg.governor.vram_budget_gb;
            let engine = Engine::new(cfg.clone(), a.flags.contains_key("demo"));
            let avail = engine.refresh_availability().await;
            println!("{:<24} {:<9} {:>7} {:>7} {:>6}  {:<4} skills", "model", "status", "ctx", "weights", "total", "fits");
            for m in &cfg.models {
                let e = vram::estimate(m, None);
                let skills: Vec<String> = m.skills.iter().map(|(k, v)| format!("{k}:{v}")).collect();
                let st = avail.get(&m.id).cloned().unwrap_or_default();
                let st_col = match st.as_str() {
                    "ready" => color("32", &format!("{st:<9}")),
                    "missing" | "offline" => color("33", &format!("{st:<9}")),
                    _ => color("2", &format!("{st:<9}")),
                };
                println!(
                    "{:<24} {st_col} {:>7} {:>6.1}G {:>5.1}G  {:<4} {}{}",
                    m.id,
                    m.ctx,
                    e.weights,
                    e.total,
                    if e.total <= budget { "yes".to_string() } else { color("31", "no ") },
                    skills.join(" "),
                    if m.resident { "  (always loaded)" } else { "" }
                );
            }
            println!("\nVRAM budget: {budget} GB.");
            let missing: Vec<&str> = cfg.models.iter().filter(|m| avail.get(&m.id).map(|s| s == "missing").unwrap_or(false)).map(|m| m.id.as_str()).collect();
            if !missing.is_empty() {
                println!("Not downloaded yet: {}. Run `ocadox pull` to download the Ollama ones.", missing.join(", "));
            }
            let mut offline: Vec<&str> = cfg.models.iter().filter(|m| avail.get(&m.id).map(|s| s == "offline").unwrap_or(false)).map(|m| m.backend.as_str()).collect();
            offline.sort();
            offline.dedup();
            if !offline.is_empty() {
                println!("Backends not answering: {}. Start them, or set \"enabled\": false on their models.", offline.join(", "));
            }
        }
        "pull" => pull(&a).await?,
        "night" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            engine.refresh_availability().await;
            if a.pos.first().map(String::as_str) == Some("export") {
                let skill = a.flags.get("skill").cloned().unwrap_or_else(|| "code".into());
                let dir = engine.cfg.read().unwrap().state_dir().join("night").join("export");
                let (n, p) = ocadox_core::nightshift::export(&engine, &skill, &dir)?;
                println!("Wrote {n} verified {skill} examples and {p} tournament pairs to {}", dir.display());
                return Ok(());
            }
            let mut rx = engine.bus.subscribe();
            let printer = tokio::spawn(async move {
                while let Ok(e) = rx.recv().await {
                    if e["type"] == "night" {
                        if let Some(t) = e["text"].as_str() {
                            println!("{t}");
                        }
                    }
                }
            });
            let summary = ocadox_core::nightshift::run_once(&engine).await;
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            printer.abort();
            let summary = summary?;
            println!("\nNight shift report:");
            for r in summary["reports"].as_array().into_iter().flatten() {
                println!("  {} ({}): {}", r["model"].as_str().unwrap_or(""), r["skill"].as_str().unwrap_or(""), match r["result"].as_str().unwrap_or("") {
                    "promoted" => format!("promoted {} ({:.1} vs {:.1})", r["candidate"].as_str().unwrap_or(""), r["new_score"].as_f64().unwrap_or(0.0), r["old_score"].as_f64().unwrap_or(0.0)),
                    "kept" => format!("kept the current model ({:.1} vs {:.1} for the new adapter)", r["old_score"].as_f64().unwrap_or(0.0), r["new_score"].as_f64().unwrap_or(0.0)),
                    _ => r["why"].as_str().unwrap_or("").to_string(),
                });
            }
        }
        "fit" => {
            let cfg = load_cfg(&a)?;
            let Some(id) = a.pos.first() else { bail!("Usage: ocadox fit <model-id> [--ctx=N]") };
            let m = cfg.model(id)?;
            let ctx = a.flags.get("ctx").and_then(|c| c.parse().ok());
            let e = vram::estimate(m, ctx);
            let budget = cfg.governor.vram_budget_gb;
            println!(
                "{} at {} tokens: {:.1} GB weights + {:.1} GB KV cache + {:.1} GB overhead = {:.1} GB ({})",
                m.id,
                ctx.unwrap_or(m.ctx),
                e.weights,
                e.kv,
                e.overhead,
                e.total,
                if e.exact { "exact KV" } else { "estimated KV" }
            );
            println!("Longest context that fits in {budget:.1} GB: {} tokens", vram::max_context(m, budget));
        }
        "route" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            let skills: Vec<String> = if a.pos.is_empty() { SKILLS.iter().map(|s| s.to_string()).collect() } else { a.pos.clone() };
            for s in skills {
                let r = engine.router.route(&s)?;
                let adapter = r.adapter.map(|x| format!("+{x}")).unwrap_or_default();
                println!("{s:<7} → {}{adapter}  ({})", r.model, r.reason);
            }
        }
        "bench" if a.pos.first().map(String::as_str) == Some("mine") => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            engine.refresh_availability().await;
            let skill = a.flags.get("skill").cloned().unwrap_or_else(|| "code".into());
            let limit: usize = a.flags.get("tasks").and_then(|t| t.parse().ok()).unwrap_or(6);
            let models: Vec<String> = match a.flags.get("models") {
                Some(m) => m.split(',').map(|x| x.trim().to_string()).collect(),
                None => ocadox_core::bench::candidates(&engine, &skill, 4),
            };
            let mine_n = ocadox_core::bench::tasks(&engine, limit).len();
            let source = if a.flags.contains_key("practice") {
                ocadox_core::bench::Source::Practice
            } else {
                ocadox_core::bench::Source::Auto
            };
            let practice = source == ocadox_core::bench::Source::Practice || mine_n == 0;
            let n = if practice { ocadox_core::compare::builtin().len().min(limit.max(1)) } else { mine_n };
            if practice {
                if mine_n == 0 && !a.flags.contains_key("practice") {
                    println!("{}", color("2", "No finished tasks in this project yet, so using Ocadox's built-in practice tasks."));
                }
                println!("Running {n} practice task(s) with each of: {}. Each starts in a fresh folder and is graded by tests the model never sees.\n", models.join(", "));
            } else {
                println!("Replaying your last {n} task(s) with each of: {}. Commands not on your allowlist are refused, since nobody is watching.\n", models.join(", "));
            }
            let report = ocadox_core::bench::mine_from(&engine, &skill, &models, limit, source, |m, i, r| {
                let mark = match r["score"].as_f64().unwrap_or(0.0) {
                    x if x >= 1.0 => color("32", "pass"),
                    x if x > 0.0 => color("33", "pass after fixes"),
                    _ => color("31", "fail"),
                };
                println!("  {m:<22} task {}: {mark}  {}", i + 1, r["task"].as_str().unwrap_or(""));
                let why = r["why"].as_str().map(String::from).or_else(|| r["error"].as_str().filter(|e| !e.is_empty()).map(String::from));
                if let Some(w) = why.filter(|_| r["score"].as_f64().unwrap_or(0.0) == 0.0) {
                    println!("  {}", color("2", &format!("{:<22}   why: {w}", "")));
                }
            })
            .await?;
            println!("\n{:<22} {:>6} {:>8} {:>10} {:>9}", format!("{skill} leaderboard"), "score", "passed", "first try", "avg time");
            for row in report["models"].as_array().into_iter().flatten() {
                println!(
                    "{:<22} {:>6.1} {:>6}/{:<2} {:>9} {:>8.0}s",
                    row["model"].as_str().unwrap_or(""),
                    row["score"].as_f64().unwrap_or(0.0),
                    row["passed"].as_u64().unwrap_or(0),
                    n,
                    row["first_try"].as_u64().unwrap_or(0),
                    row["avg_seconds"].as_f64().unwrap_or(0.0)
                );
            }
            if a.flags.contains_key("apply") {
                ocadox_core::bench::apply(&engine, &report)?;
                println!("\nSaved these as {skill} skill scores in .ocadox/scores.json; routing uses them from now on.");
            } else {
                println!("\nAdd --apply to use these as {skill} skill scores for routing.");
            }
        }
        "bench" if a.pos.first().map(String::as_str) == Some("share") => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            engine.monitor.refresh().await;
            let r = ocadox_core::leaderboard::share(&engine, a.pos.get(1).map(Path::new))?;
            println!("For LocalBench:  {}\nTo submit:       {}", r["csv"].as_str().unwrap_or(""), r["json"].as_str().unwrap_or(""));
            println!("{}", color("2", "Only model names, scores, your GPU and VRAM are in them: no task text, files or code."));
            if a.flags.contains_key("send") {
                let b = ocadox_core::leaderboard::send(&engine, &r["submission"]).await?;
                println!("Sent. {}", b);
            }
        }
        "bench" => {
            if a.pos.first().map(String::as_str) != Some("import") || a.pos.len() < 2 {
                bail!("Usage: ocadox bench import <results.json|results.csv>  |  ocadox bench mine [--skill=code] [--models=a,b] [--tasks=6] [--practice] [--apply]  |  ocadox bench share [report.json] [--send]");
            }
            let cfg = load_cfg(&a)?;
            let r = localbench::import(Path::new(&a.pos[1]), &cfg.state_dir())?;
            println!("Imported {} rows into {}", r.rows, cfg.state_dir().join("scores.json").display());
            if let Some(o) = r.scores.as_object() {
                for (m, s) in o {
                    println!("  {m}: {}", s["skills"]);
                }
            }
            if !r.unmapped.is_empty() {
                println!("Categories with no matching skill (ignored): {}", r.unmapped.join(", "));
            }
        }
        "serve" => {
            let cfg = load_cfg(&a)?;
            let port: u16 = a.flags.get("port").and_then(|p| p.parse().ok()).unwrap_or(7878);
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            engine.start();
            // The one that's always on answers your messages.
            ocadox_core::messages::start(engine.clone());
            let bind = tailscale_or(a.flags.get("bind"))?;
            // Listening on Tailscale means phones can reach it: the phone token, too.
            let lan = a.flags.contains_key("lan") || bind.is_some();
            ocadox_core::server::serve(engine, port, lan, bind).await?;
        }
        "pair" => {
            // The link and code for the Ocadox phone app (or a browser), for a
            // Ocadox that's serving with --lan or --bind (a VPS, say).
            let cfg = load_cfg(&a)?;
            let port: u16 = a.flags.get("port").and_then(|p| p.parse().ok()).unwrap_or(7879);
            let engine = Engine::new(cfg, false);
            let token = ocadox_core::server::lan_token(&engine);
            let url = ocadox_core::server::phone_link(port, &token).ok_or_else(|| anyhow::anyhow!("This machine has no home-network or Tailscale address. Install Tailscale and run `tailscale up`."))?;
            println!("Scan this with the Ocadox phone app (or open {url}):\n{}", ocadox_core::server::qr_text(&url));
            println!("Anyone with this link can drive Ocadox, so keep it private. Delete .ocadox/lan-token to make a new one.");
        }
        "run" => run(&a).await?,
        "chat" | "tui" => chat(&a).await?,
        "ask" => {
            let mut a = a;
            a.flags.insert("mode".into(), "ask".into());
            run(&a).await?
        }
        "issue" | "review-pr" => {
            let Some(r) = a.pos.first().cloned() else { bail!("Usage: ocadox issue <number or link>   or   ocadox review-pr <number> [--post]") };
            let mut a = a;
            a.flags.insert(if a.cmd == "issue" { "issue".into() } else { "review-pr".into() }, r);
            a.pos = vec!["(from GitHub)".into()];
            run(&a).await?
        }
        "pr" => {
            bail!("Add --pr to `ocadox run` or `ocadox issue` to open a pull request when the run finishes, or use Open a pull request in the app.");
        }
        "doctor" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            engine.start();
            engine.refresh_availability().await;
            let ids: Vec<String> = a.pos.clone();
            println!("Checking {}… each model is loaded in turn.\n", if ids.is_empty() { "every turned-on model".to_string() } else { ids.join(", ") });
            ocadox_core::doctor::run(&engine, &ids, |r| {
                let ok = r["ok"].as_bool().unwrap_or(false);
                println!("{} {}{}", if ok { color("32", "✓") } else { color("33", "!") }, color("1", r["model"].as_str().unwrap_or("")),
                    color("2", &format!("  tool calls: {} as text, {} native, context: {} (server {}), {}", r["tool_calls"].as_str().unwrap_or("-"), r["native_tools"].as_str().unwrap_or("-"), r["ctx"]["config"], r["ctx"]["server"].as_u64().map(|x| x.to_string()).unwrap_or_else(|| "?".into()), r["tok_s"].as_f64().map(|t| format!("{t} tok/s")).unwrap_or_else(|| "speed ?".into()))));
                for p in r["problems"].as_array().into_iter().flatten().chain(r["notes"].as_array().into_iter().flatten()) {
                    println!("    {}", p.as_str().unwrap_or(""));
                }
            })
            .await?;
        }
        "tune" => {
            let cfg = load_cfg(&a)?;
            let out = ocadox_core::tune::write(&cfg);
            let files = out["files"].as_array().cloned().unwrap_or_default();
            if files.is_empty() {
                println!("No Ollama or llama.cpp models in your config, so there's nothing to tune.");
            }
            for f in files {
                println!("{}\n{}", color("1", &format!("── {} ({})", f["name"].as_str().unwrap_or(""), f["path"].as_str().unwrap_or(""))), f["text"].as_str().unwrap_or(""));
            }
        }
        "pack" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            // --no-lineup: what the brain learned, without your model list
            // (moving to a machine with a different GPU, like a K80 VPS).
            let parts = ocadox_core::pack::Parts { adapters: !a.flags.contains_key("no-adapters"), lineup: !a.flags.contains_key("no-lineup"), ..ocadox_core::pack::Parts::all() };
            match a.pos.first().map(String::as_str) {
                Some("export") => {
                    let r = ocadox_core::pack::export(&engine, a.pos.get(1).map(String::as_str).unwrap_or(""), a.flags.get("description").map(String::as_str).unwrap_or(""), parts)?;
                    println!("Wrote {} ({:.1} MB): {}", r["path"].as_str().unwrap_or(""), r["bytes"].as_f64().unwrap_or(0.0) / 1e6, r["contents"]);
                }
                Some("show") | Some("import") => {
                    let Some(f) = a.pos.get(1) else { bail!("Usage: ocadox pack show|import <file.ocadoxpack>") };
                    let p = ocadox_core::pack::preview(Path::new(f))?;
                    println!("{}\n{}\nContents: {}", color("1", p["name"].as_str().unwrap_or("")), p["description"].as_str().unwrap_or(""), p["contents"]);
                    if a.pos[0] == "import" {
                        if !a.flags.contains_key("yes") {
                            print!("Import it? Nothing you have is replaced. [y/N] ");
                            use std::io::Write;
                            let _ = std::io::stdout().flush();
                            let mut l = String::new();
                            std::io::stdin().read_line(&mut l)?;
                            if !matches!(l.trim().to_lowercase().as_str(), "y" | "yes") {
                                return Ok(());
                            }
                        }
                        let r = ocadox_core::pack::import(&engine, Path::new(f), parts).await?;
                        println!("{}", serde_json::to_string_pretty(&r)?);
                    }
                }
                _ => bail!("Usage: ocadox pack export [name] [--description=...] [--no-adapters] [--no-lineup]   |   ocadox pack show|import <file.ocadoxpack> [--yes] [--no-lineup]"),
            }
        }
        "compare" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            engine.start();
            engine.monitor.refresh().await;
            engine.refresh_availability().await;
            let mut names = vec!["ocadox".to_string()];
            if let Some(w) = a.flags.get("with") {
                names.extend(w.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty() && x != "ocadox"));
            }
            let mut custom: Vec<&str> = a.flags.keys().filter_map(|k| k.strip_prefix("agent-")).collect();
            custom.sort();
            for k in custom {
                if !names.iter().any(|n| n == k) {
                    names.push(k.to_string());
                }
            }
            let agents = names.iter().map(|n| ocadox_core::compare::agent(n, a.flags.get(&format!("agent-{n}")).map(String::as_str))).collect::<Result<Vec<_>>>()?;
            let mut tasks = ocadox_core::compare::suite(a.flags.get("suite").map(Path::new))?;
            if let Some(n) = a.flags.get("tasks").and_then(|n| n.parse::<usize>().ok()) {
                tasks.truncate(n);
            }
            let minutes = a.flags.get("minutes").and_then(|m| m.parse().ok()).unwrap_or(15);
            println!("{} task(s) × {}. Each runs alone in a fresh folder; hidden tests decide.\n", tasks.len(), names.join(", "));
            let r = ocadox_core::compare::compare(&engine, &agents, &tasks, minutes, |r| {
                let mark = if r["pass"] == true { color("32", "pass") } else { color("31", "fail") };
                println!("  {:<12} {:<16} {mark} {}s", r["agent"].as_str().unwrap_or(""), r["task"].as_str().unwrap_or(""), r["seconds"]);
            })
            .await?;
            println!("\n{}", ocadox_core::compare::markdown(&r));
            println!("{}", color("2", &format!("Saved to {}", engine.cfg.read().unwrap().state_dir().join("compare").display())));
        }
        // Prints the macOS sandbox profile agent commands run under (for checking it by hand).
        "sandbox-profile" => {
            let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
            println!("{}", ocadox_core::sandbox::seatbelt_profile(&[cwd.as_str()], a.flags.contains_key("offline")));
        }
        "board-server" => {
            let port = a.flags.get("port").and_then(|p| p.parse().ok()).unwrap_or(7890);
            let data = a.flags.get("data").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("leaderboard.jsonl"));
            ocadox_core::server::board_server(port, data).await?;
        }
        "node" => {
            let port: u16 = a.flags.get("port").and_then(|p| p.parse().ok()).unwrap_or(7880);
            let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_else(|_| ".".into());
            // --bind=tailscale listens only on this machine's Tailscale address (for a VPS).
            let bind = tailscale_or(a.flags.get("bind"))?;
            let opts = ocadox_core::server::NodeOpts { bind, ollama: a.flags.get("ollama").cloned() };
            ocadox_core::server::node(port, std::path::Path::new(&home).join(".ocadox-node-token"), opts).await?;
        }
        "setup" if a.pos.first().map(String::as_str) == Some("power") => {
            // Let Ocadox set the GPU power cap from now on (admin/root, asked once).
            let st = ocadox_core::hw::powercap::status().await;
            if st["supported"] != true {
                println!("{}", st["how"].as_str().unwrap_or(""));
                return Ok(());
            }
            println!("{}", ocadox_core::hw::powercap::allow(true).await?);
        }
        "setup" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            engine.start();
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            let s = ocadox_core::setup::scan(&engine).await;
            println!("{}", color("1", "Your hardware"));
            println!("  GPU: {} ({} GB)", s["gpu"]["name"].as_str().unwrap_or("none found"), s["vram_gb"]);
            let backs = s["backends"].as_array().cloned().unwrap_or_default();
            if backs.is_empty() {
                println!("  No model server found. Install Ollama from https://ollama.com, start it, and run `ocadox setup` again.");
                return Ok(());
            }
            for b in &backs {
                println!("  {} at {} ({} models)", b["kind"].as_str().unwrap_or(""), b["url"].as_str().unwrap_or(""), b["models"].as_array().map(|m| m.len()).unwrap_or(0));
            }
            println!("\n{}", color("1", "Models that fit"));
            let mut lineup = s["lineup"].as_array().cloned().unwrap_or_default();
            // --only-pulled: just the models already downloaded (a slow GPU,
            // or a server where you picked the models yourself).
            if a.flags.contains_key("only-pulled") {
                let have = s["pulled_fit"].as_array().cloned().unwrap_or_default();
                if have.is_empty() {
                    anyhow::bail!("None of the models Ocadox knows are downloaded here (or they don't fit this GPU). Pull some first (ollama pull qwen3:14b), or run ocadox setup without --only-pulled.");
                }
                lineup = have
                    .into_iter()
                    .map(|mut m| {
                        m["pulled"] = serde_json::json!(true);
                        m
                    })
                    .collect();
            }
            for m in &lineup {
                println!("  {:<20} {:<24} {:>5.1} GB  best at {:<7} {}", m["id"].as_str().unwrap_or(""), m["model"].as_str().unwrap_or(""), m["file_gb"].as_f64().unwrap_or(0.0), m["best"].as_str().unwrap_or(""), if m["pulled"] == true { color("32", "downloaded") } else { color("33", "to download") });
            }
            let to_get: f64 = lineup.iter().filter(|m| m["pulled"] != true).filter_map(|m| m["file_gb"].as_f64()).sum();
            println!("\nTo download: about {:.0} GB.", to_get);
            if !a.flags.contains_key("yes") {
                print!("Write ocadox.config.json with these and download what's missing? [y/N] ");
                use std::io::Write;
                let _ = std::io::stdout().flush();
                let mut l = String::new();
                std::io::stdin().read_line(&mut l)?;
                if !matches!(l.trim().to_lowercase().as_str(), "y" | "yes") {
                    println!("Nothing changed.");
                    return Ok(());
                }
            }
            let ids: Vec<String> = lineup.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect();
            let r = ocadox_core::setup::apply(&engine, &ids).await?;
            println!("Wrote {}", r["path"].as_str().unwrap_or(""));
            let mut names: Vec<String> = lineup.iter().filter(|m| m["pulled"] != true).filter_map(|m| m["model"].as_str().map(String::from)).collect();
            names.push("nomic-embed-text".into());
            let mut rx = engine.bus.subscribe();
            let printer = tokio::spawn(async move {
                while let Ok(e) = rx.recv().await {
                    if e["type"] == "pull" && e["status"] == "done" {
                        println!("  downloaded {}", e["model"].as_str().unwrap_or(""));
                    }
                }
            });
            ocadox_core::setup::pull(&engine, &names).await?;
            printer.abort();
            println!("\nChecking the models (ocadox doctor)…");
            ocadox_core::doctor::run(&engine, &[], |r| println!("  {} {}", if r["ok"] == true { color("32", "✓") } else { color("33", "!") }, r["model"].as_str().unwrap_or(""))).await?;
            power_cap_offer(a.flags.contains_key("yes")).await;
            println!("\nDone. Start Ocadox with `ocadox serve` (or the desktop app) in your project.");
        }
        "docs" => {
            let cfg = load_cfg(&a)?;
            if a.pos.is_empty() {
                for p in ocadox_core::docs::packages(&cfg.workspace) {
                    println!("{:<7} {:<32} {:<12}{}", p.eco, p.name, p.version, if p.direct { "" } else { "  (indirect)" });
                }
            } else {
                print!("{}", ocadox_core::docs::search(&cfg.workspace, &cfg.state_dir(), a.flags.get("package").map(String::as_str).unwrap_or(""), &a.pos.join(" ")));
            }
        }
        "vps" => vps_cmd(&a).await?,
        "machines" => {
            // Other computers' GPUs, yours or rented: list, add, remove, speed,
            // and whether this computer runs models too.
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            let arg = |i: usize| a.pos.get(i).cloned().unwrap_or_default();
            let list = match a.pos.first().map(String::as_str) {
                None | Some("list") => engine.call("machines", vec![]).await?,
                Some("add") => {
                    let r = engine.call("addMachine", vec![serde_json::json!(arg(1)), serde_json::json!(arg(2))]).await?;
                    println!("Added {} ({}), with {} model(s).", r["name"].as_str().unwrap_or(""), r["gpu"].as_str().unwrap_or("GPU unknown"), r["models"].as_array().map(|m| m.len()).unwrap_or(0));
                    engine.call("machines", vec![]).await?
                }
                Some("remove") => engine.call("removeMachine", vec![serde_json::json!(arg(1))]).await?,
                Some("speed") => {
                    let v: f64 = arg(2).parse().map_err(|_| anyhow::anyhow!("Give a speed from 0.05 to 1, like: ocadox machines speed k80 0.2"))?;
                    engine.call("setMachineSpeed", vec![serde_json::json!(arg(1)), serde_json::json!(v)]).await?
                }
                Some("run") => {
                    let to = match arg(1).as_str() {
                        "here" | "local" | "this" => "here",
                        "elsewhere" | "vps" | "rented" | "remote" | "away" => "elsewhere",
                        "both" | "all" => "both",
                        _ => anyhow::bail!("Where should models run? ocadox machines run here | elsewhere | both"),
                    };
                    let r = engine.call("setModelsRunOn", vec![serde_json::json!(to)]).await?;
                    println!("{}", match to {
                        "here" => "Models run only on this computer.",
                        "elsewhere" => "Models run only on your VPS or rented GPUs; this computer's GPU stays free. Your code stays here.",
                        _ => "Models run on every machine.",
                    });
                    r
                }
                Some("local") => {
                    let on = !matches!(arg(1).as_str(), "off" | "no" | "false");
                    let r = engine.call("setLocalGpu", vec![serde_json::json!(on)]).await?;
                    println!("{}", if on { "Models can run on this computer." } else { "Models now run only on your other machines; this computer's GPU stays free." });
                    r
                }
                Some(other) => anyhow::bail!("ocadox machines has no `{other}`. Try: list, add <address> <token>, remove <id>, run here|elsewhere|both, speed <id> <0.05-1>"),
            };
            for m in list.as_array().into_iter().flatten() {
                let gpu = m["gpu"]["name"].as_str().unwrap_or(if m["id"] == "local" { "no NVIDIA GPU" } else { "GPU unknown" });
                let mut extra = String::new();
                if m["id"] == "local" && m["runs_models"] == false {
                    extra = color("33", "  runs no models (local off)");
                } else if m["speed"].as_f64().map(|s| s < 0.99).unwrap_or(false) {
                    extra = format!("  speed {}", m["speed"]);
                }
                if m["online"] == false {
                    extra.push_str(&color("31", "  offline"));
                }
                println!("{:<14} {:<28} {:>5.1} / {:>5.1} GB{}", m["id"].as_str().unwrap_or(""), gpu, m["used_gb"].as_f64().unwrap_or(0.0), m["vram_gb"].as_f64().unwrap_or(0.0), extra);
            }
        }
        "offline" => {
            let cfg = load_cfg(&a)?;
            let on = !matches!(a.pos.first().map(String::as_str), Some("off"));
            cfg.persist(|raw| raw["offline"] = serde_json::json!(on));
            println!("Offline mode is {}. {}", if on { "on" } else { "off" }, if on { "Ocadox won't connect outside your network; GitHub features are off." } else { "" });
        }
        "map" | "find" | "symbol" => {
            let cfg = load_cfg(&a)?;
            let ws = cfg.workspace.clone();
            let cache = cfg.state_dir().join("index");
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            match a.cmd.as_str() {
                "map" => {
                    let focus = a.flags.get("focus").cloned().unwrap_or_default();
                    let max = a.flags.get("chars").and_then(|c| c.parse().ok()).unwrap_or(6000);
                    print!("{}", ocadox_core::symbols::index(&ws, Some(&cache)).map(&focus, max));
                }
                "symbol" => print!("{}", ocadox_core::symbols::find_symbol(&ws, Some(&cache), &a.pos.join(" "))),
                _ => print!("{}", ocadox_core::search::find_text(&engine, &ws, &a.pos.join(" ")).await),
            }
        }
        "learn" => {
            let cfg = load_cfg(&a)?;
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            let list = if a.flags.contains_key("list") || a.pos.is_empty() {
                ocadox_core::context::lessons(&engine)
            } else if let Some(n) = a.flags.get("forget").and_then(|n| n.parse::<usize>().ok()) {
                ocadox_core::context::remove_lesson(&engine, n.saturating_sub(1))?
            } else {
                ocadox_core::context::add_lesson(&engine, &a.pos.join(" "))?
            };
            if list.is_empty() {
                println!("No lessons yet. Teach one: ocadox learn \"tests live in tests/, not next to the code\"");
            }
            for (i, l) in list.iter().enumerate() {
                println!("{:>2}. {l}", i + 1);
            }
        }
        _ => {
            println!(
                "Ocadox: a local-model brain that splits work across specialist models.

  ocadox setup [--only-pulled]      find your GPU, pick models that fit, download them, write the config
  ocadox setup power                let the governor set the GPU power cap (asks for admin/root once)
  ocadox node [--port=7880]         run on another computer to lend its GPU to your main Ocadox
            [--bind=tailscale]    listen only on its Tailscale address (a VPS)
            [--ollama=URL]        where its Ollama answers, if not 127.0.0.1:11434
  ocadox pack export|show|import    share your setup (lineup, scores, lessons, commands, brief, adapters)
  ocadox compare [--with=aider,opencode] [--agent-NAME='cmd {{task}}'] [--suite=dir] [--tasks=N] [--minutes=15]
                                  the same tasks through Ocadox and other agents; hidden tests decide
  ocadox bench share [--send]       your leaderboard as a LocalBench CSV and a submission (no task text or code)
  ocadox board-server [--port=7890] [--data=leaderboard.jsonl]   host a shared leaderboard
  ocadox report [--tasks]           one file to attach to a bug report (no keys, no task text unless --tasks)
  ocadox benchmark polyglot [--languages=rust,python] [--limit=N] [--model=id] [--attempts=N] [--fresh]
                                  Aider's 225-exercise benchmark, to compare with published frontier scores
  ocadox skills                     know-how agents load when a task matches (SKILL.md folders)
  ocadox agents                     your custom agents (use one: start a task with @name, or --agent=name)
  ocadox lsp                        which language servers agents can use for lookups
  ocadox init [--preset=3090]       create ocadox.config.json here
  ocadox models                     list models with VRAM estimates
  ocadox fit <model> [--ctx=N]      will it fit? longest context that fits
  ocadox route [skill...]           show which model each kind of step goes to
  ocadox bench import <file>        import LocalBench results as skill scores
  ocadox bench mine [--apply]       replay your own past tasks to rank models on your code
                                  (no tasks yet, or --practice: 5 built-in tasks with hidden tests)
  ocadox pull [--only=a,b] [--yes]  download missing Ollama models
  ocadox night [export]             run the night shift now (or just export training data)
  ocadox run \"task\" [--yes]         run a task in the terminal: one agent works until the tests pass
                                  --plan: the brain plans steps first (--review: check the plan)
                                  --attempts=N: try the whole task N times; your tests pick
                                  --agent=name: one of your custom agents (or start with @name)
                                  --scope=src/ui: only change files in that folder (comma-separate several)
                                  --quiet: don't ask anything, show only the result
  ocadox copy [back|update]         work in a full copy of this repository; bring the changes back when they work
  ocadox book [new|next|export]     write a book chapter by chapter: start one, write the next chapter, put it together
  ocadox media [setup|image|video]  local images and video: what's set up, download models, make one
  ocadox media paint out.png        paint with your own art engine (art.app), no AI; paint-video records it
  ocadox media promo out.png --title=..  a painting laid out as a thumbnail, post, story, banner or poster
  ocadox audio [setup voice,music]  local voices, music and sound effects: what's set up, download them
  ocadox audio speak \"line\" out.wav --voice=\"gruff old dwarf\"   a voice line (--like=clip.wav to copy a voice)
  ocadox audio music \"lo-fi piano, rain\" out.mp3 [--seconds=90] [--lyrics=song.txt]
  ocadox audio sound coin out.wav [--seed=N]   a game sound effect: coin, jump, laser, explosion, hit, powerup, blip, click
  ocadox audio mix video.mp4 music.mp3 out.mp4 [--keep] [--volume=0.8]   put sound on a video
  ocadox shortcut [--folder=dir] [--name=..]  a desktop shortcut that opens the terminal app on a project
  ocadox chat [--scope=dir] [--quiet] the full-screen terminal app: chat with Ocadox, see each step and the model the brain picked (--plain for plain lines)
                                  (/diff, /merge, /discard, /new, /ask, /help, /quit)
  ocadox ask \"question\"             answer a question about the project, change nothing
  ocadox learn \"lesson\"             teach a rule for this project (--list, --forget=N)
  ocadox issue <n> [--pr]           work on a GitHub issue; --pr opens a pull request when it's done
  ocadox review-pr <n> [--post]     review a pull request; --post adds the review to it
  ocadox worker                     your AI coworkers: hire one (new name --template=engineer), give it a job (ask),
                                  teach it (teach), see its memory, add a routine, or let it go (remove)
  ocadox worker desk <name>         what's on a worker's own desk (its files between jobs)
  ocadox message [token <t>|pair]   message your workers from your phone with a Telegram bot of your own
  ocadox web read <url> [--question=..]  read a page with your local models; ocadox web search \"query\"
  ocadox connect [add <name>|remove <name>]  ready-made connections: github, browser, blender, folders, notion
  ocadox connect search <words> | install <name> | url <name> <address>   any MCP server: from the registry, or hosted
  ocadox connect login <name>       sign in again (in your browser) to a hosted server
  ocadox mcp [setup]                 Ocadox as an MCP server (stdio) for VS Code, Claude Desktop or Cursor; setup shows the config
  ocadox keep [on|off|a,b]          keep models loaded together so the GPU never swaps (shows the plan; on keeps it)
  ocadox doctor [model...]          check each model works as an agent here (context, tool calls, speed)
  ocadox tune                       write faster server settings (llama-swap, Ollama) to .ocadox/tune/
  ocadox docs [query] [--package=x]  your locked packages, or search their real APIs offline
  ocadox vps add root@<address>     connect a VPS or rented GPU server over SSH (an address, or paste the ssh line your provider gave you; asks for the password once)
  ocadox vps setup [id] [--server]  set it up: driver, Tailscale, Ollama/ollama37, models; --server runs Ocadox there all the time;
                                    --data-dir=/mnt/data keeps models and Docker's storage on a bigger disk mounted there
             [--servers='ollama llamacpp vllm'] [--models=...] [--llamacpp=owner/repo/file.gguf] [--repo=URL]
  ocadox vps status|logs [id]       its GPU, services and models; a service's log
  ocadox vps pull-model|remove-model [id] <model>   qwen3:14b, or owner/repo/file.gguf for llama.cpp
  ocadox vps restart [id] <service> | update [id] | reboot [id]
  ocadox vps push|pull [id]         send this project and what the brain learned to its Ocadox, or bring them back
  ocadox machines [list]            your other machines' GPUs (yours or rented)
  ocadox machines add <addr> <tok>  add one (from `ocadox node` on it)
  ocadox machines run elsewhere     run models only on your VPS / rented GPUs (keep this GPU free)
  ocadox machines run here|both     only this computer, or every machine
  ocadox machines speed <id> <x>    how fast it is next to this computer (0.2 for a K80)
  ocadox offline [on|off]           keep everything inside your network
  ocadox map [--focus=\"text\"]       the ranked project outline the models see
  ocadox find \"what it does\"        search code by meaning
  ocadox symbol <name>              where something is defined and used
  ocadox serve [--port=7878]        open the UI in your browser
  ocadox serve --bind=tailscale     on a VPS: run Ocadox all the time, reached only over Tailscale
  ocadox pair [--port=7879]         the link and QR code for the Ocadox phone app

  Add --demo to any command to try it with a simulated GPU and scripted models.
  Desktop app: ocadox-app [--demo]"
            );
        }
    }
    Ok(())
}

async fn run(a: &Args) -> Result<()> {
    let task = a.pos.join(" ");
    if task.trim().is_empty() {
        bail!("Usage: ocadox run \"what to build\" [--demo] [--yes]");
    }
    let cfg = load_cfg(a)?;
    let engine = Engine::new(cfg, a.flags.contains_key("demo"));
    let yes = a.flags.contains_key("yes");
    let quiet = a.flags.contains_key("quiet") || engine.cfg.read().unwrap().quiet;
    let mut rx = engine.bus.subscribe();
    engine.start();
    let opts = ocadox_core::engine::RunOpts {
        quiet: Some(quiet),
        mode: a.flags.get("mode").cloned(),
        // --plan: the brain plans steps first. Default: the agent (or default_style in the config).
        style: if a.flags.contains_key("plan") || a.flags.contains_key("review") { Some("steps".into()) } else { a.flags.get("style").cloned() },
        agent: a.flags.get("agent").cloned(),
        attempts: a.flags.get("attempts").and_then(|n| n.parse().ok()),
        scope: a.flags.get("scope").map(|s| vec![s.clone()]),
        review: a.flags.contains_key("review") && !yes,
        ..Default::default()
    };
    let started = if let Some(i) = a.flags.get("issue") {
        ocadox_core::github::from_issue(&engine, i, opts).await?
    } else if let Some(p) = a.flags.get("review-pr") {
        ocadox_core::github::review_pr(&engine, p).await?
    } else {
        engine.start_run_opts(&task, opts)?
    };
    if a.flags.contains_key("issue") || a.flags.contains_key("review-pr") {
        println!("{}", color("2", started.task.lines().next().unwrap_or("")));
    }
    let run_id = started.id.clone();

    let final_state = watch(&engine, &mut rx, &run_id, yes || quiet, quiet).await;

    let runs = engine.runs.lock().unwrap().clone();
    if let Some(r) = runs.iter().find(|r| r.id == run_id) {
        if final_state == "done" && a.flags.contains_key("pr") && r.mode == "build" {
            match ocadox_core::github::open_pr(&engine, r).await {
                Ok(v) => println!("\nOpened a pull request: {}", v["url"].as_str().unwrap_or("")),
                Err(e) => println!("\n{}", color("31", &format!("Couldn't open a pull request: {e}"))),
            }
        } else if final_state == "done" && a.flags.contains_key("post") && r.source.as_deref().map(|s| s.starts_with("pr #")).unwrap_or(false) {
            match ocadox_core::github::post_review(&engine, r).await {
                Ok(_) => println!("\nPosted the review on the pull request."),
                Err(e) => println!("\n{}", color("31", &format!("Couldn't post the review: {e}"))),
            }
        } else if let Some(b) = r.sandbox.branch().filter(|_| r.sandbox.is_worktree() && r.mode == "build") {
            println!("\nChanges are on branch {b}. Review with `git diff HEAD...{b}`, merge with `git merge --squash {b}`, or rerun with --pr to open a pull request.");
        }
    }
    if final_state != "done" {
        std::process::exit(1);
    }
    Ok(())
}

/// Read one line from the terminal (None at the end of input).
async fn read_line(prompt: &str) -> Option<String> {
    use std::io::Write;
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    tokio::task::spawn_blocking(|| {
        let mut l = String::new();
        match std::io::stdin().read_line(&mut l) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(l.trim().to_string()),
        }
    })
    .await
    .ok()
    .flatten()
}

const CHAT_HELP: &str = "Type a task to start. When it's done, what you type next continues it, with its changes in place.
  /diff      show the changes so far
  /merge     keep them: merge into your project
  /discard   throw them away
  /new       start a fresh task (the current changes stay on their branch)
  /ask ...   ask a question about the project; nothing is changed
  /quit      leave (unmerged changes stay on their branch)";

/// An ongoing session in the terminal, like `ocadox run` that keeps going:
/// each message continues the last task until you merge, discard or start anew.
async fn chat(a: &Args) -> Result<()> {
    let cfg = load_cfg(a)?;
    let ws = cfg.workspace.clone();
    let engine = Engine::new(cfg, a.flags.contains_key("demo"));
    let yes = a.flags.contains_key("yes");
    let quiet = a.flags.contains_key("quiet") || engine.cfg.read().unwrap().quiet;
    // In a terminal: the full-screen app. Piped, or with --plain: plain lines.
    use std::io::IsTerminal;
    if std::io::stdout().is_terminal() && std::io::stdin().is_terminal() && !a.flags.contains_key("plain") {
        return tui::run(engine, tui::Opts { agent: a.flags.get("agent").cloned(), scope: a.flags.get("scope").cloned(), quiet, yes }).await;
    }
    let mut rx = engine.bus.subscribe();
    engine.start();
    println!("{}", color("1", &format!("Ocadox chat in {ws}{}", if quiet { " (quiet)" } else { "" })));
    println!("{}", color("2", CHAT_HELP));
    let mut current: Option<std::sync::Arc<ocadox_core::run::Run>> = None;
    loop {
        let Some(line) = read_line(&color("36", "\n> ")).await else { break };
        let (cmd, rest) = line.split_once(' ').map(|(c, r)| (c, r.trim())).unwrap_or((line.as_str(), ""));
        let id = current.as_ref().map(|r| serde_json::json!(r.id));
        match cmd {
            "" => continue,
            "/quit" | "/exit" | "/q" => break,
            "/help" | "/?" => println!("{CHAT_HELP}"),
            "/diff" | "/merge" | "/discard" if id.is_none() => println!("Nothing yet: type a task first."),
            "/diff" => {
                let d = engine.call("diff", vec![id.unwrap()]).await?;
                let text = d["diff"].as_str().unwrap_or("");
                println!("{}", if text.trim().is_empty() { "No changes yet." } else { text });
            }
            "/merge" => {
                let r = engine.call("merge", vec![id.unwrap()]).await?;
                println!("{}", if r["ok"] == true { color("32", r["message"].as_str().filter(|m| !m.is_empty()).unwrap_or("Merged.")) } else { color("31", &format!("Couldn't merge: {}", r["message"].as_str().unwrap_or(""))) });
                if r["ok"] == true {
                    current = None;
                }
            }
            "/discard" => {
                engine.call("discard", vec![id.unwrap()]).await?;
                println!("Discarded. The next message starts a new task.");
                current = None;
            }
            "/new" => {
                if let Some(b) = current.as_ref().and_then(|r| r.sandbox.branch()) {
                    println!("{}", color("2", &format!("The last changes stay on branch {b}.")));
                }
                current = None;
                println!("The next message starts a new task.");
            }
            "/ask" if rest.is_empty() => println!("Ask what? For example: /ask where is the login handled?"),
            _ if cmd.starts_with('/') && cmd != "/ask" => println!("No command {cmd}. Type /help for the list."),
            _ => {
                let ask = cmd == "/ask";
                let text = if ask { rest } else { line.as_str() };
                let started = match (&current, ask) {
                    (Some(prev), false) => engine.follow_up(prev, text).await,
                    _ => engine.start_run_opts(
                        text,
                        ocadox_core::engine::RunOpts {
                            mode: ask.then(|| "ask".to_string()),
                            agent: a.flags.get("agent").cloned(),
                            attempts: a.flags.get("attempts").and_then(|n| n.parse().ok()),
                            scope: a.flags.get("scope").map(|s| vec![s.clone()]),
                            quiet: Some(quiet),
                            ..Default::default()
                        },
                    ),
                };
                let run = match started {
                    Ok(r) => r,
                    Err(e) => {
                        println!("{}", color("31", &e.to_string()));
                        continue;
                    }
                };
                let state = watch(&engine, &mut rx, &run.id, yes, quiet).await;
                if !ask {
                    if state == "done" {
                        println!("{}", color("2", "Keep going with another message, or /diff, /merge, /discard."));
                    }
                    current = Some(run);
                }
            }
        }
    }
    if let Some(b) = current.as_ref().filter(|r| r.state() != "merged").and_then(|r| r.sandbox.branch()) {
        println!("Your changes weren't merged; they're on branch {b}.");
    }
    Ok(())
}

/// A quiet run's one message: how it ended, what changed, whether the checks
/// passed, and the commands it skipped because it doesn't ask.
fn quiet_result(e: &serde_json::Value, detail: &str) -> String {
    let st = e["state"].as_str().unwrap_or("");
    let task = e["task"].as_str().unwrap_or("");
    let mut out = if st == "done" { color("32", &format!("✓ Done: {task}")) } else { color("31", &format!("✗ {}: {task}", if st == "stopped" { "Stopped" } else { "Didn't finish" })) };
    let why = e["error"].as_str().unwrap_or(detail);
    if st != "done" && !why.is_empty() {
        out.push_str(&format!("\n  {why}"));
    }
    let files = e["files"].as_u64().unwrap_or(0);
    out.push_str("\n ");
    if files > 0 {
        out.push_str(&format!(" Changed {files} file{} (+{} -{}).", if files == 1 { "" } else { "s" }, e["added"], e["removed"]));
    }
    out.push_str(match (e["checked"].as_bool().unwrap_or(false), st == "done") {
        (true, true) => " Checks passed.",
        (true, false) => " Checks didn't pass.",
        (false, _) => " No checks were run.",
    });
    let skipped: Vec<&str> = e["skipped"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
    if !skipped.is_empty() {
        out.push_str(&format!("\n  {}", color("33", &format!("Skipped, because they need approval: {}", skipped.join("; ")))));
    }
    out
}

/// Print a run's events as they happen, ask about commands and plans, and
/// return how it ended: done, failed or stopped.
async fn watch(engine: &std::sync::Arc<Engine>, rx: &mut tokio::sync::broadcast::Receiver<serde_json::Value>, run_id: &str, yes: bool, quiet: bool) -> String {
    let mut detail = String::new();
    loop {
        let e = match rx.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break "failed".to_string(),
        };
        let s = |k: &str| e[k].as_str().unwrap_or("").to_string();
        // Quiet: nothing while it works, then only the result.
        if quiet {
            match s("type").as_str() {
                "run" if s("runId") == run_id && !s("detail").is_empty() => detail = s("detail"),
                "answer" if s("runId") == run_id => println!("\n{}\n{}", color("1", &format!("Answer ({})", s("model"))), s("text")),
                "quiet-done" if s("runId") == run_id => {
                    let st = s("state");
                    println!("{}", quiet_result(&e, &detail));
                    break st;
                }
                _ => {}
            }
            continue;
        }
        match s("type").as_str() {
            "route" => println!("\n{}{}", color("35", &format!("◆ {} → {}", s("stepId"), s("model"))), color("2", &format!("  {}", s("reason")))),
            "step" => {
                let st = e["step"]["status"].as_str().unwrap_or("");
                if st == "done" || st == "failed" {
                    let mark = if st == "done" { color("32", "✓") } else { color("31", "✗") };
                    println!("{mark} {}: {}", e["step"]["id"].as_str().unwrap_or(""), e["step"]["summary"].as_str().unwrap_or(""));
                }
            }
            "tool" => {
                let args: String = e["args"].to_string().chars().take(90).collect();
                println!("{}{}{}", color("36", &format!("  · {} ", s("tool"))), color("2", &args), if e["ok"].as_bool().unwrap_or(true) { String::new() } else { color("31", " failed") });
            }
            "spill" => println!("{}", color("33", &format!("  ! {}", s("text")))),
            "repair" => println!("{}", color("33", &format!("  ↺ {} from {}: {}", if e["fixed"].as_bool().unwrap_or(false) { "fixed a bad reply" } else { "asked to retry" }, s("model"), s("error")))),
            "model" => println!("{}", color("2", &format!("  [{} {}{}]", s("id"), s("state"), e["gb"].as_f64().map(|g| format!(" {g:.1} GB")).unwrap_or_default()))),
            "check" => println!("{}{}", if e["ok"].as_bool().unwrap_or(false) { color("32", "  check passed: ") } else { color("31", "  check failed: ") }, s("command")),
            "note" => println!("{}", color("2", &format!("  note: {}", s("text")))),
            "doubt" => {
                let n = e["lines"].as_array().map(|a| a.len()).unwrap_or(0);
                println!("{}", color("33", &format!("  ? {} was unsure about {n} line(s) in {}", s("model"), s("path"))));
            }
            "look" => println!("{}", color(if e["ok"].as_bool().unwrap_or(false) { "32" } else { "33" }, &format!("  👁 {} looked at {} (round {}): {}{}", s("model"), s("stepId"), e["round"], if e["ok"].as_bool().unwrap_or(false) { "looks right".to_string() } else { format!("{} problem(s)", e["issues"].as_array().map(|a| a.len()).unwrap_or(0)) }, e["score"].as_f64().map(|x| format!(", {x:.0}/100")).unwrap_or_default()))),
            "receipt" if s("runId") == run_id => println!("\n{}", receipt_line(&e["receipt"])),
            "answer" if s("runId") == run_id => println!("\n{}\n{}", color("1", &format!("Answer ({})", s("model"))), s("text")),
            "plan-review" if s("runId") == run_id => {
                println!("\n{}", color("1", "The plan:"));
                for st in e["steps"].as_array().into_iter().flatten() {
                    println!("  {} ({}): {}{}", st["id"].as_str().unwrap_or(""), st["kind"].as_str().unwrap_or(""), st["goal"].as_str().unwrap_or(""), st["files"].as_array().filter(|f| !f.is_empty()).map(|f| color("2", &format!("  [{}]", f.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")))).unwrap_or_default());
                }
                print!("{}", color("33", "\n  Enter to start, or type what to change and the planner will try again: "));
                use std::io::Write;
                let _ = std::io::stdout().flush();
                let ans = tokio::task::spawn_blocking(|| {
                    let mut l = String::new();
                    let _ = std::io::stdin().read_line(&mut l);
                    l.trim().to_string()
                })
                .await
                .unwrap_or_default();
                let (m, arg) = if ans.is_empty() || ["y", "yes"].contains(&ans.to_lowercase().as_str()) { ("approvePlan", serde_json::Value::Null) } else { ("replan", serde_json::json!(ans)) };
                let _ = engine.call(m, vec![serde_json::json!(run_id), arg]).await;
            }
            "tournament" => match s("state").as_str() {
                "start" => println!("{}", color("35", &format!("  ⚔ tournament for {}: {}", s("stepId"), e["models"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" vs ")).unwrap_or_default()))),
                "entry" => println!("{}", color("2", &format!("    {} {}: +{} -{}{}", e["entry"]["model"].as_str().unwrap_or(""), if e["entry"]["finished"] == true { "finished" } else { "didn't finish" }, e["entry"]["added"], e["entry"]["removed"], match e["entry"]["passed"].as_bool() { Some(true) => ", checks pass", Some(false) => ", checks fail", None => "" }))),
                "winner" => println!("{}", color("32", &format!("    winner: {} ({})", s("model"), s("why")))),
                "pages" => {
                    let dir = engine.cfg.read().unwrap().state_dir().join("looks").join(s("runId"));
                    let pages = e["pages"].as_array().cloned().unwrap_or_default();
                    for p in &pages {
                        let n = p["n"].as_u64().unwrap_or(0);
                        let shot = dir.join(format!("{}-t{n}-desktop.png", s("stepId")));
                        println!("{}", color("2", &format!("    page {n} ({}): {:.0}/100  {}", p["model"].as_str().unwrap_or(""), p["score"].as_f64().unwrap_or(0.0), shot.display())));
                    }
                    if e["choose"] == true && !yes {
                        let suggested = e["suggested"].as_u64().unwrap_or(1);
                        print!("{}", color("33", &format!("\n  Which page should win? Open the screenshots above. [Enter = {suggested}] ")));
                        use std::io::Write;
                        let _ = std::io::stdout().flush();
                        let ans = tokio::task::spawn_blocking(|| {
                            let mut l = String::new();
                            let _ = std::io::stdin().read_line(&mut l);
                            l.trim().to_string()
                        })
                        .await
                        .unwrap_or_default();
                        let n = ans.parse::<u64>().unwrap_or(suggested);
                        let _ = engine.call("pickEntrant", vec![serde_json::json!(s("runId")), serde_json::json!(s("stepId")), serde_json::json!(n)]).await;
                    } else if e["choose"] == true {
                        let n = e["suggested"].as_u64().unwrap_or(1);
                        let _ = engine.call("pickEntrant", vec![serde_json::json!(s("runId")), serde_json::json!(s("stepId")), serde_json::json!(n)]).await;
                    }
                }
                _ => {}
            },
            "stuck" => println!("{}", color(if e["stopped"] == true { "31" } else { "33" }, &format!("  ⟲ {}: {}", s("model"), s("text")))),
            "diagnostics" if e["ok"] == false => println!("{}", color("33", &format!("  ✗ errors in {} after the edit; sent back to the model", s("file")))),
            "hook" if e["ok"] == false => println!("{}", color("33", &format!("  hook failed: {}", s("command")))),
            "cache" => println!("{}", color("2", &format!("  {} {}'s project context", if s("action") == "restored" { "restored" } else { "saved" }, s("model")))),
            "governor" => {
                let reasons: Vec<String> = e["reasons"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                println!("{}", color("33", &if reasons.is_empty() { "  resumed".to_string() } else { format!("  paused: {}", reasons.join(", ")) }));
            }
            "approval" => {
                let id = s("id");
                if yes {
                    engine.approvals.answer(&id, true, false);
                } else {
                    print!("{}{} [y/N/a=always] ", color("33", "\n  Allow command? "), s("command"));
                    use std::io::Write;
                    let _ = std::io::stdout().flush();
                    let ans = tokio::task::spawn_blocking(|| {
                        let mut l = String::new();
                        let _ = std::io::stdin().read_line(&mut l);
                        l.trim().to_lowercase()
                    })
                    .await
                    .unwrap_or_default();
                    engine.approvals.answer(&id, matches!(ans.as_str(), "y" | "yes" | "a"), ans == "a");
                }
            }
            "run" if s("runId") == run_id => {
                let st = s("state");
                let detail = s("detail");
                println!("\n{}{}", color("1", &format!("Run {st}")), if detail.is_empty() { String::new() } else { format!(": {detail}") });
                if ["done", "failed", "stopped"].contains(&st.as_str()) {
                    break st;
                }
            }
            "log" if s("level") != "info" => println!("{}", color("33", &format!("  {}: {}", s("level"), s("text")))),
            _ => {}
        }
    }
}

/// `ocadox book`: start a book, write the next chapter, put the book together.
async fn book(a: &Args) -> Result<()> {
    let here = std::env::current_dir()?;
    match a.pos.first().map(String::as_str).unwrap_or("") {
        "new" => {
            let Some(title) = a.pos.get(1) else { bail!("Usage: ocadox book new \"Title\" [--premise=\"two or three sentences\"]") };
            let slug: String = title.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect::<String>().split('-').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-");
            let dir = here.join(if slug.is_empty() { "book".to_string() } else { slug });
            let made = ocadox_core::book::scaffold(&dir, title, a.flags.get("premise").map(String::as_str).unwrap_or(""))?;
            // Bring this folder's model setup along, pointed at the book.
            let cfg = here.join("ocadox.config.json");
            if cfg.is_file() && !dir.join("ocadox.config.json").exists() {
                let mut raw: serde_json::Value = serde_json::from_str(std::fs::read_to_string(&cfg)?.trim_start_matches('\u{feff}'))?;
                raw["workspace"] = serde_json::json!(".");
                std::fs::write(dir.join("ocadox.config.json"), serde_json::to_string_pretty(&raw)? + "\n")?;
            }
            println!("{}", color("32", &format!("Started \"{title}\" in {}", dir.display())));
            println!("  Made: {}", made.join(", "));
            println!("Next: fill in WRITING.md, characters.md and outline.md (or ask Ocadox to: ocadox run \"Outline the book from the premise\"),");
            println!("then cd into it and run ocadox book next for each chapter. ocadox book export puts it together.");
        }
        "next" => {
            let words = a.flags.get("words").and_then(|w| w.parse().ok()).unwrap_or(3000);
            let (n, task) = ocadox_core::book::next_task(&here, words)?;
            println!("{}", color("2", &format!("Writing chapter {n}.")));
            let mut flags = a.flags.clone();
            flags.remove("words");
            run(&Args { cmd: "run".into(), pos: vec![task], flags }).await?;
        }
        "export" => {
            let made = ocadox_core::book::export(&here).await?;
            println!("{}", color("32", &format!("Put {} chapter(s) together:", ocadox_core::book::chapters(&here).len())));
            for p in &made {
                println!("  {}", p.display());
            }
            if !made.iter().any(|p| p.extension().is_some_and(|e| e == "epub")) {
                println!("{}", color("2", "For an EPUB, install pandoc (Windows: winget install JohnMacFarlane.Pandoc) and export again."));
            }
        }
        "" | "status" => {
            if !here.join("outline.md").is_file() {
                println!("This folder isn't a book. Start one: ocadox book new \"Title\"");
                return Ok(());
            }
            let planned = ocadox_core::book::outline(&here);
            let done = ocadox_core::book::chapters(&here);
            println!("{} of {} chapters written.", done.len(), planned.len());
            for (n, t) in &planned {
                let mark = if done.iter().any(|d| d.0 == *n) { color("32", "✓") } else { color("2", "·") };
                println!("  {mark} {n:>2}. {t}");
            }
        }
        other => bail!("No `ocadox book {other}`. Try: ocadox book new \"Title\", ocadox book next, ocadox book export, ocadox book."),
    }
    Ok(())
}

/// `ocadox media`: what's set up, downloading models, and making images or
/// videos straight from the terminal (handy for marketing art).
async fn media(a: &Args) -> Result<()> {
    let cfg = load_cfg(a)?;
    let engine = Engine::new(cfg, false);
    let sub = a.pos.first().map(String::as_str).unwrap_or("");
    match sub {
        "" | "status" => {
            let st = ocadox_core::media::status(&engine);
            println!("Images and video, in {}", st["dir"].as_str().unwrap_or(""));
            for p in st["presets"].as_array().into_iter().flatten() {
                let ready = p["installed"] == true;
                println!(
                    "  {} {:<14} {}{}",
                    if ready { color("32", "✓") } else { color("2", "·") },
                    p["id"].as_str().unwrap_or(""),
                    p["label"].as_str().unwrap_or(""),
                    if ready { String::new() } else { color("2", &format!("  ({} GB to download)", p["to_download_gb"])) }
                );
            }
            println!("  Agents use: {} images, {} video.", st["image_quality"].as_str().unwrap_or(""), st["video_quality"].as_str().unwrap_or(""));
            if st["ffmpeg"] != true {
                println!("{}", color("2", "  Watching videos needs ffmpeg (Windows: winget install Gyan.FFmpeg)."));
            }
            println!("{}", color("2", "Set up: ocadox media setup fast-image,fast-video (or all). Make one: ocadox media image \"prompt\" out.png [--quality]"));
        }
        "setup" => {
            let which = a.pos.get(1).cloned().unwrap_or_else(|| "fast-image,fast-video".into());
            let ids: Vec<String> = if which == "all" { ocadox_core::media::PRESETS.iter().filter(|p| p.quality != "k80").map(|p| p.id.to_string()).collect() } else { which.split(',').map(|s| s.trim().to_string()).collect() };
            let mut rx = engine.bus.subscribe();
            let show = tokio::spawn(async move {
                while let Ok(e) = rx.recv().await {
                    if e["type"] == "media" && e["state"] == "download" {
                        let (done, total) = (e["done"].as_f64().unwrap_or(0.0), e["total"].as_f64().unwrap_or(0.0));
                        println!("  {} {:.1} / {:.1} GB", e["file"].as_str().unwrap_or(""), done / 1e9, total / 1e9);
                    }
                }
            });
            let r = ocadox_core::media::setup(&engine, &ids).await;
            show.abort();
            r?;
            println!("{}", color("32", "Ready. Agents can now make images and video during tasks."));
        }
        "image" | "video" => {
            let (Some(prompt), Some(out)) = (a.pos.get(1), a.pos.get(2)) else {
                bail!("Usage: ocadox media {sub} \"what it shows\" {} [--quality] [--width=N --height=N]{}", if sub == "image" { "out.png" } else { "out.webm" }, if sub == "video" { " [--seconds=N]" } else { " [--seed=N]" });
            };
            let num = |k: &str| a.flags.get(k).and_then(|v| v.parse::<f64>().ok());
            let ask = ocadox_core::media::Ask {
                prompt: prompt.clone(),
                quality: Some(if a.flags.contains_key("quality") { "quality" } else { "fast" }.to_string()),
                width: num("width").map(|w| w as u32),
                height: num("height").map(|h| h as u32),
                seconds: num("seconds"),
                seed: a.flags.get("seed").and_then(|s| s.parse().ok()),
            };
            let path = std::env::current_dir()?.join(out);
            if ocadox_core::media::ready(&engine, sub) {
                println!("{}", color("2", &format!("Making the {sub}. The language models are unloaded while it runs.")));
            }
            println!("{}", ocadox_core::media::make(&engine, "cli", None, sub, &ask, &path).await?);
        }
        // Your own art engine (no AI): a painting, or a process video of one.
        "paint" | "paint-video" => {
            let Some(out) = a.pos.get(1) else {
                bail!("Usage: ocadox media {sub} out.{} [--style=mine] [--seed=N] [--photo=shot.png]{}", if sub == "paint" { "png" } else { "mp4" }, if sub == "paint-video" { " [--seconds=70] [--shape=vt|sq|ig|hz] [--sound]" } else { "" });
            };
            let here = std::env::current_dir()?;
            let p = ocadox_core::art::Paint {
                style: a.flags.get("style").cloned().unwrap_or_else(|| "mine".into()),
                seed: a.flags.get("seed").and_then(|s| s.parse().ok()),
                photo: a.flags.get("photo").map(|f| here.join(f)),
                seconds: a.flags.get("seconds").and_then(|s| s.parse().ok()),
                shape: a.flags.get("shape").cloned(),
                sound: a.flags.contains_key("sound"),
                border: if a.flags.contains_key("no-border") { Some(false) } else { None },
            };
            let path = here.join(out);
            println!("{}", if sub == "paint" { ocadox_core::art::paint(&engine, "cli", &p, &path).await? } else { ocadox_core::art::process_video(&engine, "cli", &p, &path).await? });
        }
        "promo" => {
            let (Some(out), Some(title)) = (a.pos.get(1), a.flags.get("title")) else {
                bail!("Usage: ocadox media promo out.png --title=\"Headline\" [--kind=thumbnail|square|portrait|story|banner|poster] [--subtitle=..] [--cta=..] [--style=mine] [--seed=N] [--photo=shot.png] [--logo=logo.png] [--font=serif]");
            };
            let here = std::env::current_dir()?;
            let p = ocadox_core::art::Promo {
                kind: a.flags.get("kind").cloned().unwrap_or_else(|| "square".into()),
                title: title.clone(),
                subtitle: a.flags.get("subtitle").cloned().unwrap_or_default(),
                cta: a.flags.get("cta").cloned().unwrap_or_default(),
                logo: a.flags.get("logo").map(|f| here.join(f)),
                font: a.flags.get("font").cloned().unwrap_or_default(),
                paint: ocadox_core::art::Paint { style: a.flags.get("style").cloned().unwrap_or_else(|| "mine".into()), seed: a.flags.get("seed").and_then(|s| s.parse().ok()), photo: a.flags.get("photo").map(|f| here.join(f)), ..Default::default() },
            };
            println!("{}", ocadox_core::art::promo(&engine, "cli", &p, &here.join(out)).await?);
        }
        other => bail!("No `ocadox media {other}`. Try: ocadox media, ocadox media setup, ocadox media image, ocadox media video, ocadox media paint, ocadox media paint-video, ocadox media promo."),
    }
    Ok(())
}

/// Local voices, music and sound effects.
async fn audio(a: &Args) -> Result<()> {
    let cfg = load_cfg(a)?;
    let engine = Engine::new(cfg, false);
    let here = std::env::current_dir()?;
    let sub = a.pos.first().map(String::as_str).unwrap_or("");
    // The brain says which engine it picked and why.
    let mut rx = engine.bus.subscribe();
    let show = tokio::spawn(async move {
        while let Ok(e) = rx.recv().await {
            if e["type"] == "route" {
                println!("{}", color("2", &format!("Using {}", e["reason"].as_str().unwrap_or(""))));
            } else if e["type"] == "media" && e["state"] == "setup" && e["text"].as_str().map(|t| !t.is_empty()) == Some(true) {
                println!("  {}", e["text"].as_str().unwrap_or(""));
            }
        }
    });
    let r: Result<()> = async {
        match sub {
            "" | "status" => {
                let st = ocadox_core::audio::status(&engine);
                println!("Voices, music and sound effects, in {}", st["dir"].as_str().unwrap_or(""));
                for e in st["engines"].as_array().into_iter().flatten() {
                    let ready = e["ready"] == true;
                    println!("  {} {:<6} {}", if ready { color("32", "✓") } else { color("2", "·") }, e["kind"].as_str().unwrap_or(""), e["label"].as_str().unwrap_or(""));
                }
                if st["mix"] != true {
                    println!("{}", color("2", "  Putting sound on video needs ffmpeg (Windows: winget install Gyan.FFmpeg)."));
                }
                println!("{}", color("2", "Set up: ocadox audio setup voice,music (several GB; sound effects need nothing)."));
            }
            "setup" => {
                let which = a.pos.get(1).cloned().unwrap_or_else(|| "voice,music".into());
                let ids: Vec<String> = which.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                ocadox_core::audio::setup(&engine, &ids).await?;
                println!("{}", color("32", "Ready. Agents can now make this audio during tasks."));
            }
            "speak" => {
                let (Some(text), Some(out)) = (a.pos.get(1), a.pos.get(2)) else {
                    bail!("Usage: ocadox audio speak \"what is said\" out.wav [--voice=\"how it sounds\"] [--like=clip.wav --like-text=\"what the clip says\"] [--language=English]");
                };
                let s = ocadox_core::audio::Speak {
                    text: text.clone(),
                    voice: a.flags.get("voice").cloned().unwrap_or_default(),
                    like: a.flags.get("like").map(|f| here.join(f)),
                    like_text: a.flags.get("like-text").cloned().unwrap_or_default(),
                    language: a.flags.get("language").cloned().unwrap_or_default(),
                    speaker: a.flags.get("speaker").cloned().unwrap_or_default(),
                };
                println!("{}", ocadox_core::audio::speak(&engine, "cli", None, &s, &here.join(out)).await?);
            }
            "music" => {
                let (Some(prompt), Some(out)) = (a.pos.get(1), a.pos.get(2)) else {
                    bail!("Usage: ocadox audio music \"style, mood, instruments, tempo\" out.mp3 [--seconds=60] [--lyrics=song.txt] [--seed=N]");
                };
                let lyrics = match a.flags.get("lyrics") {
                    Some(f) if here.join(f).is_file() => std::fs::read_to_string(here.join(f))?,
                    Some(text) => text.clone(),
                    None => String::new(),
                };
                let m = ocadox_core::audio::Music { prompt: prompt.clone(), lyrics, seconds: a.flags.get("seconds").and_then(|s| s.parse().ok()).unwrap_or(60), seed: a.flags.get("seed").and_then(|s| s.parse().ok()) };
                println!("{}", color("2", "Making the music. The language models are unloaded while it runs."));
                println!("{}", ocadox_core::audio::music(&engine, "cli", None, &m, &here.join(out)).await?);
            }
            "sound" => {
                let (Some(kind), Some(out)) = (a.pos.get(1), a.pos.get(2)) else {
                    bail!("Usage: ocadox audio sound <{}> out.wav [--seed=N]", ocadox_core::sfx::KINDS.join("|"));
                };
                println!("{}", ocadox_core::audio::sound(&engine, "cli", kind, a.flags.get("seed").and_then(|s| s.parse().ok()), &here.join(out))?);
            }
            "mix" => {
                let (Some(v), Some(au), Some(out)) = (a.pos.get(1), a.pos.get(2), a.pos.get(3)) else {
                    bail!("Usage: ocadox audio mix video.mp4 sound.mp3 out.mp4 [--keep] [--volume=1]");
                };
                println!("{}", ocadox_core::audio::mix(&here.join(v), &here.join(au), &here.join(out), a.flags.get("volume").and_then(|s| s.parse().ok()).unwrap_or(1.0), a.flags.contains_key("keep")).await?);
            }
            other => bail!("No `ocadox audio {other}`. Try: ocadox audio, ocadox audio setup, ocadox audio speak, ocadox audio music, ocadox audio sound, ocadox audio mix."),
        }
        Ok(())
    }
    .await;
    // Let the last messages print.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    show.abort();
    r
}

/// Keep models loaded together, so the GPU doesn't swap between them.
async fn keep(a: &Args) -> Result<()> {
    let cfg = load_cfg(a)?;
    let engine = Engine::new(cfg, a.flags.contains_key("demo"));
    engine.refresh_availability().await;
    let show = |p: &serde_json::Value| {
        for m in p["keep"].as_array().into_iter().flatten() {
            println!("  {} {:<20} {:.1} GB", color("32", "●"), m["id"].as_str().unwrap_or(""), m["gb"].as_f64().unwrap_or(0.0));
        }
        println!("  {:.1} of {:.1} GB", p["gb"].as_f64().unwrap_or(0.0), p["budget"].as_f64().unwrap_or(0.0));
    };
    match a.pos.first().map(String::as_str).unwrap_or("") {
        "" => {
            let p = ocadox_core::keep::plan(&engine);
            let now: Vec<&str> = p["now"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
            println!("Kept loaded now: {}", if now.is_empty() { "none".to_string() } else { now.join(", ") });
            println!("The best set that fits together:");
            show(&p);
            println!("{}", color("2", "Keep these: ocadox keep on. Your own pick: ocadox keep model-a,model-b. Stop: ocadox keep off."));
        }
        "off" => {
            ocadox_core::keep::apply(&engine, &[]).await?;
            println!("No models are kept loaded now. Ocadox loads each when it's needed.");
        }
        which => {
            let ids: Vec<String> = if which == "on" {
                ocadox_core::keep::plan(&engine)["keep"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(String::from)).collect()
            } else {
                which.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
            };
            if ids.is_empty() {
                bail!("No model fits in the GPU. Check your models are downloaded (ocadox models --check).");
            }
            let p = ocadox_core::keep::apply(&engine, &ids).await?;
            println!("Kept loaded:");
            show(&p);
            for f in p["failed"].as_array().into_iter().flatten() {
                println!("{}", color("33", &format!("  Couldn't load {}", f.as_str().unwrap_or(""))));
            }
            println!("{}", color("2", "Saved. Ocadox loads these when it starts and won't unload them, except while it makes images, video or audio."));
        }
    }
    Ok(())
}

/// Workers: AI coworkers on your own models.
async fn worker(a: &Args) -> Result<()> {
    let cfg = load_cfg(a)?;
    let engine = Engine::new(cfg, a.flags.contains_key("demo"));
    let p = |i: usize| a.pos.get(i).cloned().unwrap_or_default();
    match p(0).as_str() {
        "" | "list" => {
            let l = ocadox_core::workers::list(&engine);
            let list = l.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("No workers yet. Hire one: ocadox worker new ada --template=engineer");
            }
            for w in &list {
                println!("{} {}  {}", color("1", w["name"].as_str().unwrap_or("")), color("2", w["role"].as_str().unwrap_or("")), color("2", &format!("({} notes, {} routines)", w["memory"], w["routines"].as_array().map(|r| r.len()).unwrap_or(0))));
                for j in w["recent"].as_array().into_iter().flatten().take(2) {
                    println!("    {} {} {}", j["at"].as_str().unwrap_or(""), j["state"].as_str().unwrap_or(""), j["task"].as_str().unwrap_or("").chars().take(70).collect::<String>());
                }
            }
            println!("{}", color("2", &format!("Templates: {}.", ocadox_core::workers::TEMPLATES.iter().map(|t| t.0).collect::<Vec<_>>().join(", "))));
        }
        "new" | "hire" => {
            let r = ocadox_core::workers::create(&engine, &p(1), a.flags.get("template").map(String::as_str).unwrap_or(""), a.flags.get("role").map(String::as_str).unwrap_or(""), a.flags.get("instructions").map(String::as_str).unwrap_or(""))?;
            println!("Hired {}. Give it a job: ocadox worker ask {} \"...\" (or start a task with @{}).", r["name"].as_str().unwrap_or(""), r["name"].as_str().unwrap_or(""), r["name"].as_str().unwrap_or(""));
            println!("{}", color("2", &format!("Its files: {}", r["dir"].as_str().unwrap_or(""))));
        }
        "ask" => {
            let (name, task) = (p(1), a.pos[2.min(a.pos.len())..].join(" "));
            if name.is_empty() || task.trim().is_empty() {
                bail!("Usage: ocadox worker ask <name> \"what to do\"");
            }
            let agent = ocadox_core::workers::is_worker(&engine, &name).then(|| name.clone()).ok_or_else(|| anyhow::anyhow!("There's no worker called {name}."))?;
            // The same as `ocadox run --agent=name`.
            let mut args = a.clone();
            args.cmd = "run".into();
            args.pos = vec![task];
            args.flags.insert("agent".into(), agent);
            return run(&args).await;
        }
        "teach" | "correct" => {
            println!("{}", ocadox_core::workers::remember(&engine, &p(1), &a.pos[2.min(a.pos.len())..].join(" "), "owner")?);
        }
        "memory" => {
            let m = ocadox_core::workers::memory_json(&engine, &p(1))?;
            for (i, n) in m["notes"].as_array().into_iter().flatten().enumerate() {
                println!("  {}. {}", i + 1, n.as_str().unwrap_or(""));
            }
            println!("{}", color("2", &format!("Forget one: ocadox worker forget {} <number>. The file: {}", p(1), m["file"].as_str().unwrap_or(""))));
        }
        "forget" => println!("{}", ocadox_core::workers::forget(&engine, &p(1), p(2).parse().unwrap_or(0))?),
        "routine" => {
            let task = a.pos[3.min(a.pos.len())..].join(" ");
            ocadox_core::workers::add_routine(&engine, &p(1), a.flags.get("days").map(String::as_str).unwrap_or(""), &p(2), &task)?;
            println!("Added. {} will do it at {} when Ocadox is running (ocadox serve or the app).", p(1), p(2));
        }
        "desk" => {
            println!("{}", ocadox_core::workers::desk_tool(&engine, &p(1), "list", "", "")?);
            println!("{}", color("2", &ocadox_core::workers::desk(&engine, &p(1)).to_string_lossy()));
        }
        "log" => {
            for j in ocadox_core::workers::log(&engine, &p(1), 30) {
                println!("  {} {:<8} {}", j["at"].as_str().unwrap_or(""), j["state"].as_str().unwrap_or(""), j["task"].as_str().unwrap_or(""));
            }
        }
        "remove" | "fire" => {
            ocadox_core::workers::remove(&engine, &p(1))?;
            println!("Removed {} and its memory.", p(1));
        }
        other => bail!("No `ocadox worker {other}`. Try: list, new, ask, teach, memory, forget, routine, log, remove."),
    }
    Ok(())
}

/// Message your workers from your phone.
async fn message(a: &Args) -> Result<()> {
    let cfg = load_cfg(a)?;
    let engine = Engine::new(cfg, a.flags.contains_key("demo"));
    match a.pos.first().map(String::as_str).unwrap_or("") {
        "" | "status" => {
            let st = ocadox_core::messages::status(&engine);
            if st["telegram"] != true {
                println!("No bot yet. In Telegram, message @BotFather, send /newbot, and give it a name.");
                println!("Then: ocadox message token <the token it gives you>");
            } else {
                println!("Telegram bot set up, {} chat{} paired.", st["paired"], if st["paired"] == 1 { "" } else { "s" });
                println!("{}", color("2", "Pair your phone: ocadox message pair. Ocadox answers while the app or `ocadox serve` is running."));
            }
        }
        "token" => {
            ocadox_core::messages::set_token(&engine, a.pos.get(1).map(String::as_str).unwrap_or(""))?;
            println!("Saved. Restart the app or `ocadox serve`, then pair your phone: ocadox message pair");
        }
        "pair" => {
            if engine.cfg.read().unwrap().messages.telegram_token.is_empty() {
                bail!("Set up the bot first: ocadox message token <token from @BotFather>");
            }
            let code = ocadox_core::messages::pair_code(&engine);
            println!("Send this to your bot in Telegram within 10 minutes:\n\n  /pair {code}\n");
            println!("{}", color("2", "Ocadox (the app or `ocadox serve`) has to be running to answer."));
        }
        other => bail!("No `ocadox message {other}`. Try: ocadox message, ocadox message token <t>, ocadox message pair."),
    }
    Ok(())
}

/// Read or search the web with your local models.
async fn web(a: &Args) -> Result<()> {
    let cfg = load_cfg(a)?;
    let engine = std::sync::Arc::new(Engine::new(cfg, a.flags.contains_key("demo")));
    engine.refresh_availability().await;
    match (a.pos.first().map(String::as_str), a.pos.get(1)) {
        (Some("read"), Some(url)) => {
            let q = a.flags.get("question").cloned().unwrap_or_default();
            println!("{}", ocadox_core::web::read(&engine, "cli", None, url, &q).await?.0);
        }
        (Some("search"), Some(_)) => println!("{}", ocadox_core::web::search(&engine, &a.pos[1..].join(" ")).await?),
        _ => bail!("Usage: ocadox web read <url> [--question=\"what you need\"], or ocadox web search \"query\""),
    }
    Ok(())
}

/// Ready-made connections (MCP servers) for apps you use.
async fn connect(a: &Args) -> Result<()> {
    let cfg = load_cfg(a)?;
    let engine = std::sync::Arc::new(Engine::new(cfg, a.flags.contains_key("demo")));
    // A browser sign-in: say so, with the address in case the browser didn't open.
    let mut rx = engine.bus.subscribe();
    tokio::spawn(async move {
        while let Ok(e) = rx.recv().await {
            if e["type"] == "oauth" {
                println!("Sign in to {} in your browser. If it didn't open, go to:\n{}", e["name"].as_str().unwrap_or(""), e["url"].as_str().unwrap_or(""));
            }
        }
    });
    match a.pos.first().map(String::as_str).unwrap_or("") {
        "login" => {
            let name = a.pos.get(1).cloned().unwrap_or_default();
            let r = ocadox_core::connections::login(&engine, &name).await?;
            println!("Signed in to {name} ({} tools).", r["tools"]);
        }
        "" | "list" => {
            let l = ocadox_core::connections::list(&engine);
            for p in l["presets"].as_array().into_iter().flatten() {
                let mark = if p["added"] == true { color("32", "✓") } else if p["ready"] == true { color("2", "·") } else { color("33", "!") };
                println!("{mark} {:<8} {}", p["id"].as_str().unwrap_or(""), p["what"].as_str().unwrap_or(""));
                if p["ready"] != true {
                    println!("           {}", color("33", p["fix"].as_str().unwrap_or("")));
                }
            }
            for o in l["others"].as_array().into_iter().flatten() {
                println!("{} {:<8} (your own)", color("32", "✓"), o["name"].as_str().unwrap_or(""));
            }
            println!("{}", color("2", "Add one: ocadox connect add github --token=<token>. Folders: ocadox connect add folders --folders=\"D:\\Art;D:\\Music\"."));
        }
        "add" => {
            let id = a.pos.get(1).cloned().unwrap_or_default();
            let p = ocadox_core::connections::PRESETS.iter().find(|p| p.id == id).ok_or_else(|| anyhow::anyhow!("There's no ready-made connection called {id}. Try: ocadox connect"))?;
            let mut secrets = serde_json::Map::new();
            for (k, label, where_) in p.secrets {
                let v = if *k == "FOLDERS" { a.flags.get("folders") } else { a.flags.get("token") };
                match v {
                    Some(v) => {
                        secrets.insert(k.to_string(), serde_json::json!(v));
                    }
                    None => bail!("{} needs its {} (from {where_}): add --{}=...", p.name, label.to_lowercase(), if *k == "FOLDERS" { "folders" } else { "token" }),
                }
            }
            println!("{}", color("2", &format!("Starting {}…", p.name)));
            let r = ocadox_core::connections::add(&engine, &id, &secrets).await?;
            println!("Connected {} ({} tools). Agents get them when a task is about it, or when you write #{id}.", p.name, r["tools"]);
            if !p.note.is_empty() {
                println!("{}", color("2", p.note));
            }
        }
        "search" => {
            let q = a.pos[1.min(a.pos.len())..].join(" ");
            let r = ocadox_core::connections::search(&engine, &q).await?;
            let list = r.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("Nothing in the MCP Registry matches \"{q}\".");
            }
            for s in &list {
                let ways: Vec<String> = s["ways"].as_array().into_iter().flatten().map(|w| format!("{}{}", w["how"].as_str().unwrap_or(""), if w["ready"] == true { "" } else { " (not installed here)" })).collect();
                println!("{}  {}", color("1", s["name"].as_str().unwrap_or("")), color("2", &ways.join(", ")));
                println!("    {}", s["description"].as_str().unwrap_or("").chars().take(110).collect::<String>());
            }
            if !list.is_empty() {
                println!("{}", color("2", "Install: ocadox connect install <name> [--how=npx|uv|docker|hosted] [--KEY=value ...]"));
            }
        }
        "install" => {
            let name = a.pos.get(1).cloned().unwrap_or_default();
            let found = ocadox_core::connections::search(&engine, &name).await?;
            let s = found.as_array().into_iter().flatten().find(|s| s["name"] == name.as_str()).cloned().ok_or_else(|| anyhow::anyhow!("The MCP Registry has no server called {name}. Search with ocadox connect search <words>."))?;
            let ways = s["ways"].as_array().cloned().unwrap_or_default();
            let how = match a.flags.get("how") {
                Some(h) => h.clone(),
                // On this computer first, and only what's installed here.
                None => ways.iter().find(|w| w["how"] != "hosted" && w["ready"] == true).or_else(|| ways.iter().find(|w| w["how"] == "hosted")).and_then(|w| w["how"].as_str()).unwrap_or("").to_string(),
            };
            let way = ways.iter().find(|w| w["how"] == how.as_str()).ok_or_else(|| anyhow::anyhow!("{name} can't run with {how} here."))?;
            let mut values = serde_json::Map::new();
            for q in way["ask"].as_array().into_iter().flatten() {
                let key = q["key"].as_str().unwrap_or("");
                match a.flags.get(key) {
                    Some(v) => {
                        values.insert(key.to_string(), serde_json::json!(v));
                    }
                    None if q["default"].is_null() => bail!("{name} asks for {key} ({}). Add --{key}=...", q["label"].as_str().unwrap_or("")),
                    None => {}
                }
            }
            if how == "hosted" {
                println!("{}", color("2", "This one is hosted: the app's data goes to that service. Your models stay local."));
            }
            let r = ocadox_core::connections::install(&engine, &name, &how, &values).await?;
            println!("Connected {} ({} tools). Agents get them when a task is about it, or when you write #{}.", r["name"].as_str().unwrap_or(""), r["tools"], r["name"].as_str().unwrap_or(""));
        }
        "url" => {
            let (Some(name), Some(url)) = (a.pos.get(1), a.pos.get(2)) else { bail!("Usage: ocadox connect url <name> <https://address> [--token=<token>] (no token: sign in in your browser)") };
            let r = ocadox_core::connections::add_url(&engine, name, url, a.flags.get("token").map(String::as_str).unwrap_or("")).await?;
            println!("Connected {} ({} tools). Its data goes to that service; your models stay local.", r["name"].as_str().unwrap_or(""), r["tools"]);
        }
        "remove" => {
            let id = a.pos.get(1).cloned().unwrap_or_default();
            ocadox_core::connections::remove(&engine, &id)?;
            println!("Removed {id}.");
        }
        other => bail!("No `ocadox connect {other}`. Try: ocadox connect, ocadox connect add <name>, ocadox connect remove <name>."),
    }
    Ok(())
}

/// Ocadox as an MCP server, so other apps can hand it tasks.
async fn mcp(a: &Args) -> Result<()> {
    if a.pos.first().map(String::as_str) == Some("setup") {
        let exe = std::env::current_exe()?.to_string_lossy().replace('\\', "\\\\");
        let ws = std::env::current_dir()?.to_string_lossy().replace('\\', "\\\\");
        println!("Add Ocadox to an app that uses MCP servers. The same entry works in most of them:\n");
        println!("Claude Desktop (claude_desktop_config.json), Cursor (.cursor/mcp.json) and others:");
        println!("{{\n  \"mcpServers\": {{\n    \"ocadox\": {{ \"command\": \"{exe}\", \"args\": [\"mcp\", \"--workspace={ws}\"] }}\n  }}\n}}\n");
        println!("VS Code (.vscode/mcp.json):");
        println!("{{\n  \"servers\": {{\n    \"ocadox\": {{ \"type\": \"stdio\", \"command\": \"{exe}\", \"args\": [\"mcp\", \"--workspace={ws}\"] }}\n  }}\n}}\n");
        println!("{}", color("2", "If the Ocadox app (or ocadox serve) is open on this project, tasks go to it; otherwise ocadox mcp runs Ocadox itself."));
        return Ok(());
    }
    // stdout is the MCP channel: nothing else may be printed to it.
    // Apps start this from anywhere: use the project's config when it has one.
    let mut a = a.clone();
    if let Some(ws) = a.flags.get("workspace").cloned() {
        ocadox_core::oldname::move_project(std::path::Path::new(&ws));
        let p = std::path::Path::new(&ws).join("ocadox.config.json");
        if p.is_file() && !a.flags.contains_key("config") {
            a.flags.insert("config".into(), p.to_string_lossy().into_owned());
        }
    }
    let cfg = load_cfg(&a)?;
    let state = cfg.state_dir();
    let backend = match ocadox_core::mcp_server::Backend::running(&state).await {
        Some(b) => b,
        None => {
            let engine = Engine::new(cfg, a.flags.contains_key("demo"));
            engine.start();
            ocadox_core::mcp_server::Backend::Local(engine)
        }
    };
    ocadox_core::mcp_server::serve_stdio(backend).await
}

/// Download enabled Ollama models that aren't on disk yet, through Ollama's /api/pull.
async fn pull(a: &Args) -> Result<()> {
    use futures_util::StreamExt;
    let cfg = load_cfg(a)?;
    let engine = Engine::new(cfg.clone(), false);
    let avail = engine.refresh_availability().await;
    let only: Option<Vec<&str>> = a.flags.get("only").map(|s| s.split(',').map(str::trim).collect());
    let todo: Vec<_> = cfg
        .models
        .iter()
        .filter(|m| only.as_ref().map(|o| o.contains(&m.id.as_str())).unwrap_or(m.enabled))
        .filter(|m| avail.get(&m.id).map(|s| s == "missing").unwrap_or(false))
        .filter(|m| cfg.backends.iter().any(|b| b.id == m.backend && b.kind == "ollama"))
        .collect();
    if todo.is_empty() {
        let offline = cfg.models.iter().any(|m| avail.get(&m.id).map(|s| s == "offline").unwrap_or(false) && cfg.backends.iter().any(|b| b.id == m.backend && b.kind == "ollama"));
        println!("{}", if offline { "Ollama isn't answering. Start it (ollama serve, or open the Ollama app) and try again." } else { "Every enabled Ollama model is already downloaded." });
        return Ok(());
    }
    let total: f64 = todo.iter().map(|m| m.file_gb.unwrap_or(0.0)).sum();
    println!("About to download {} models, roughly {total:.0} GB:", todo.len());
    for m in &todo {
        println!("  {:<18} {}  ~{:.1} GB", m.id, m.model, m.file_gb.unwrap_or(0.0));
    }
    if !a.flags.contains_key("yes") {
        print!("Continue? [y/N] ");
        use std::io::Write;
        let _ = std::io::stdout().flush();
        let mut l = String::new();
        std::io::stdin().read_line(&mut l)?;
        if !matches!(l.trim().to_lowercase().as_str(), "y" | "yes") {
            println!("Nothing downloaded.");
            return Ok(());
        }
    }
    let http = reqwest::Client::new();
    for m in todo {
        let b = cfg.backends.iter().find(|b| b.id == m.backend).unwrap();
        println!("\n{} ({})", m.id, m.model);
        let resp = http.post(format!("{}/api/pull", b.url.trim_end_matches('/'))).json(&serde_json::json!({"model": m.model, "stream": true})).send().await?;
        let mut stream = resp.bytes_stream();
        let mut buf = String::new();
        let mut failed = None;
        while let Some(chunk) = stream.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(nl) = buf.find('\n') {
                let line: String = buf.drain(..=nl).collect();
                let Ok(j) = serde_json::from_str::<serde_json::Value>(line.trim()) else { continue };
                if let Some(e) = j["error"].as_str() {
                    failed = Some(e.to_string());
                }
                let status = j["status"].as_str().unwrap_or("");
                match (j["completed"].as_f64(), j["total"].as_f64()) {
                    (Some(c), Some(t)) if t > 0.0 => print!("\r  {status}: {:.0}% of {:.1} GB      ", c / t * 100.0, t / 1e9),
                    _ => print!("\r  {status}                                   "),
                }
                use std::io::Write;
                let _ = std::io::stdout().flush();
            }
        }
        match failed {
            Some(e) => println!("\n  {}", color("31", &format!("failed: {e}"))),
            None => println!("\n  {}", color("32", "done")),
        }
    }
    Ok(())
}

/// "4m 12s · 18.2k tokens · 0.021 kWh ≈ $0.003 · the same tokens via a cloud API at your reference price ≈ $0.18"
pub fn receipt_line(r: &serde_json::Value) -> String {
    let cur = r["currency"].as_str().unwrap_or("$");
    let secs = r["seconds"].as_f64().unwrap_or(0.0) as u64;
    let toks = r["tokens_in"].as_u64().unwrap_or(0) + r["tokens_out"].as_u64().unwrap_or(0);
    let toks = if toks >= 1000 { format!("{:.1}k", toks as f64 / 1000.0) } else { toks.to_string() };
    let local = match (r["kwh"].as_f64(), r["cost"].as_f64()) {
        (Some(k), Some(c)) => format!("{k:.3} kWh, about {cur}{} of electricity", if c < 0.01 { format!("{c:.4}") } else { format!("{c:.2}") }),
        _ => "no GPU power reading, so no electricity cost".to_string(),
    };
    format!(
        "Receipt: {}m {:02}s, {toks} tokens, {local}. The same tokens through a cloud API at {cur}{}/{cur}{} per million would be about {cur}{:.3}.",
        secs / 60, secs % 60,
        r["cloud_input_per_mtok"], r["cloud_output_per_mtok"],
        r["cloud_cost"].as_f64().unwrap_or(0.0)
    )
}

/// At the end of `ocadox setup`: offer to let Ocadox set the GPU power cap, which
/// needs an administrator (Windows) or root (Linux) once.
async fn power_cap_offer(yes: bool) {
    let st = ocadox_core::hw::powercap::status().await;
    if st["supported"] != true || st["ready"] == true {
        return;
    }
    println!("\n{}", color("1", "GPU power cap"));
    println!("  The governor can cap your GPU's power (Limits, or /limit power 250 in ocadox chat).");
    println!("  {}", st["how"].as_str().unwrap_or(""));
    if yes {
        // Never ask for admin rights unattended.
        println!("{}", color("2", "  Allow it with: ocadox setup power"));
        return;
    }
    {
        print!("Allow it now? [y/N] ");
        use std::io::Write;
        let _ = std::io::stdout().flush();
        let mut l = String::new();
        if std::io::stdin().read_line(&mut l).is_err() || !matches!(l.trim().to_lowercase().as_str(), "y" | "yes") {
            println!("{}", color("2", "  Skipped. Allow it later with: ocadox setup power"));
            return;
        }
    }
    match ocadox_core::hw::powercap::allow(true).await {
        Ok(m) => println!("  {}", color("32", &m)),
        Err(e) => println!("  {}", color("33", &e.to_string())),
    }
}

/// `--bind=tailscale` is this machine's Tailscale address; anything else as given.
fn tailscale_or(flag: Option<&String>) -> anyhow::Result<Option<String>> {
    flag.map(|b| {
        if b == "tailscale" {
            ocadox_core::server::tailscale_ip().map(|i| i.to_string()).ok_or_else(|| anyhow::anyhow!("This machine has no Tailscale address. Install Tailscale and run `tailscale up` first."))
        } else {
            Ok(b.clone())
        }
    })
    .transpose()
}

/// Read a line without showing it (where the terminal allows).
fn ask_secret(prompt: &str) -> anyhow::Result<String> {
    use std::io::Write;
    print!("{prompt}");
    std::io::stdout().flush()?;
    #[cfg(unix)]
    let hide = std::process::Command::new("stty").arg("-echo").stdin(std::process::Stdio::inherit()).status().is_ok_and(|s| s.success());
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    #[cfg(unix)]
    if hide {
        let _ = std::process::Command::new("stty").arg("echo").stdin(std::process::Stdio::inherit()).status();
        println!();
    }
    read?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// `ocadox vps ...`: set up and manage a VPS or rented GPU server over SSH.
async fn vps_cmd(a: &Args) -> anyhow::Result<()> {
    use ocadox_core::vps;
    use serde_json::json;
    let arg = |i: usize| a.pos.get(i).cloned().unwrap_or_default();
    let flag = |k: &str| a.flags.get(k).cloned().unwrap_or_default();
    let need_id = || -> anyhow::Result<String> {
        let id = arg(1);
        if !id.is_empty() {
            return Ok(id);
        }
        let all = vps::list();
        match all.len() {
            1 => Ok(all[0].id.clone()),
            0 => anyhow::bail!("There's no server yet. Add one: ocadox vps add root@203.0.113.5"),
            _ => anyhow::bail!("Which server? {}", all.iter().map(|v| v.id.as_str()).collect::<Vec<_>>().join(", ")),
        }
    };
    // Commands that need Ocadox's engine (setup adds a machine; push and pull use the project).
    let engine = || -> anyhow::Result<std::sync::Arc<Engine>> { Ok(Engine::new(load_cfg(a)?, false)) };
    match a.pos.first().map(String::as_str).unwrap_or("list") {
        "list" => {
            let all = vps::list();
            if all.is_empty() {
                println!("No servers yet. Add one: ocadox vps add root@203.0.113.5   (then ocadox vps setup)");
            }
            for v in all {
                println!("{:<16} {}@{}:{}  {}{}", v.id, v.user, v.host, v.port, if v.node.is_empty() { color("33", "not set up") } else { format!("tailscale {}", v.tailscale) }, if v.ocadox.is_empty() { String::new() } else { format!("  Ocadox all the time: {}", v.ocadox) });
            }
        }
        "key" => {
            let k = vps::key().await?;
            println!("Ocadox's SSH key. Add this line to ~/.ssh/authorized_keys on your server (or its panel's SSH keys page):\n\n{}", k["public"].as_str().unwrap_or(""));
        }
        "add" | "connect" => {
            // Whatever was pasted: an address, user@host:port, or a whole `ssh -p 2222 root@host` line.
            let text = a.pos.get(1..).map(|p| p.join(" ")).unwrap_or_default();
            if text.trim().is_empty() {
                anyhow::bail!("Usage: ocadox vps add root@203.0.113.5   (or paste the ssh line your provider gave you)");
            }
            if a.flags.contains_key("user") || a.flags.contains_key("port") || a.flags.contains_key("key") {
                vps::add(&text, &flag("user"), flag("port").parse().unwrap_or(0), &flag("key"), &flag("name"))?;
            }
            let mut password = std::env::var("OCADOX_VPS_PASSWORD").unwrap_or_default();
            if a.flags.contains_key("password") && password.is_empty() {
                password = ask_secret("Server password (used once to add Ocadox's key, not saved): ")?;
            }
            let mut r = vps::connect(&text, &password, &flag("name")).await?;
            if r["need"] == "password" && password.is_empty() && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                println!("{} doesn't know Ocadox's key yet.", r["vps"]["host"].as_str().unwrap_or(""));
                password = ask_secret(&format!("Password for {}@{} (used once to add Ocadox's key, not saved; Enter to skip): ", r["vps"]["user"].as_str().unwrap_or(""), r["vps"]["host"].as_str().unwrap_or("")))?;
                if !password.is_empty() {
                    r = vps::connect(&text, &password, &flag("name")).await?;
                }
            }
            let id = r["vps"]["id"].as_str().unwrap_or("").to_string();
            let msg = r["message"].as_str().unwrap_or("");
            if r["ok"] == true {
                println!("{} {msg}", color("32", "✓"));
                println!("\nNext: ocadox vps setup {id}   (add --server to run Ocadox there all the time)");
            } else if r["need"] == "password" {
                let again = if text.trim().contains(' ') { format!("\"{}\"", text.trim()) } else { text.trim().to_string() };
                println!("{} {msg}\n\n  {}\n\nThen: ocadox vps add {again}", color("33", "!"), r["line"].as_str().unwrap_or(""));
            } else {
                println!("{} {msg}", color("33", "!"));
            }
        }
        "remove" => {
            vps::remove(&need_id()?)?;
            println!("Removed it from Ocadox's list (the server itself is unchanged; remove its machine with ocadox machines remove).");
        }
        "check" => println!("{}", serde_json::to_string_pretty(&vps::check(&vps::get(&need_id()?)?).await?)?),
        "setup" => {
            let id = need_id()?;
            let e = engine()?;
            let opts = vps::SetupOpts {
                server: a.flags.contains_key("server"),
                repo: flag("repo"),
                models: a.flags.get("models").cloned(),
                servers: flag("servers"),
                llamacpp_models: flag("llamacpp"),
                vllm_model: flag("vllm"),
                images: a.flags.contains_key("no-images").then_some(false),
                data_dir: flag("data-dir"),
                ts_authkey: flag("ts-authkey"),
            };
            let mut rx = e.bus.subscribe();
            vps::setup(e.clone(), &id, opts)?;
            loop {
                let Ok(ev) = rx.recv().await else { break };
                if ev["type"] != "vps" || ev["id"] != id.as_str() {
                    continue;
                }
                if let Some(l) = ev["line"].as_str() {
                    println!("  {l}");
                    if let Some(link) = ev["link"].as_str() {
                        println!("  {}", color("1", &format!("→ Open this to sign the server in to Tailscale: {link}")));
                    }
                }
                match ev["state"].as_str() {
                    Some("done") => {
                        println!("\n{}", color("32", ev["detail"].as_str().unwrap_or("Done.")));
                        break;
                    }
                    Some("failed") => anyhow::bail!("{}", ev["detail"].as_str().unwrap_or("The setup failed.")),
                    Some(_) => println!("{}", color("1", ev["detail"].as_str().unwrap_or(""))),
                    None => {}
                }
            }
        }
        "status" => {
            let s = vps::status(&vps::get(&need_id()?)?).await?;
            println!("{}  ({})", color("1", s["id"].as_str().unwrap_or("")), s["host"].as_str().unwrap_or(""));
            println!("  GPU:      {}", s["gpu"].as_str().filter(|g| !g.is_empty()).unwrap_or("not found"));
            println!("  Disk:     {}", s["disk"].as_str().unwrap_or(""));
            println!("  Tailscale {}   Ocadox {}", s["ts"].as_str().unwrap_or("-"), s["ocadox_version"].as_str().filter(|x| !x.is_empty()).unwrap_or("not installed"));
            for (k, v) in s["services"].as_object().into_iter().flatten() {
                let st = v.as_str().unwrap_or("");
                println!("  {:<16} {}", k, if st == "active" || st == "running" { color("32", st) } else { color("33", st) });
            }
            for m in s["models"].as_array().into_iter().flatten() {
                println!("  model  {:<9} {:<36} {}", m["server"].as_str().unwrap_or(""), m["name"].as_str().unwrap_or(""), m["size"].as_str().unwrap_or(""));
            }
        }
        "pull-model" | "remove-model" => {
            let id = need_id()?;
            let e = engine()?;
            let action = if a.pos[0] == "pull-model" { "pull" } else { "remove" };
            vps::model(&e, &vps::get(&id)?, action, &arg(2)).await?;
            println!("Done. ocadox vps status {id} shows its models.");
        }
        "restart" => println!("{}", vps::service(&vps::get(&need_id()?)?, "restart", &arg(2)).await?),
        "update" => println!("{}", vps::service(&vps::get(&need_id()?)?, "update", "").await?),
        "reboot" => println!("{}", vps::service(&vps::get(&need_id()?)?, "reboot", "").await?),
        "logs" => print!("{}", vps::logs(&vps::get(&need_id()?)?, if arg(2).is_empty() { "ocadox-node" } else { a.pos[2].as_str() }).await?),
        "push" => {
            let e = engine()?;
            println!("{}", vps::push(&e, &vps::get(&need_id()?)?).await?["message"].as_str().unwrap_or("Pushed."));
        }
        "pull" => {
            let e = engine()?;
            println!("{}", vps::pull(&e, &vps::get(&need_id()?)?).await?["message"].as_str().unwrap_or("Pulled."));
        }
        other => anyhow::bail!("ocadox vps has no `{other}`. Try: list, key, add, setup, status, pull-model, remove-model, restart, update, reboot, logs, push, pull, remove"),
    }
    let _ = json!(null);
    Ok(())
}
