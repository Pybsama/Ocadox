//! `lobe` – command line and browser mode.
//!
//!   lobe init                       create lobe.config.json here
//!   lobe models                     list models with VRAM estimates
//!   lobe fit <model> [--ctx=N]      will it fit? longest context that fits
//!   lobe route [skill...]           show which model each kind of step goes to
//!   lobe bench import <file>        import LocalBench results as skill scores
//!   lobe pull [--only=a,b] [--yes]  download missing Ollama models
//!   lobe run "task" [--yes]         run a task in the terminal
//!   lobe serve [--port=7878]        open the UI in your browser
//!
//! Add --demo to any command to use a simulated GPU and scripted models.

mod serve;

use anyhow::{bail, Result};
use lobe_core::config::SKILLS;
use lobe_core::hw::vram;
use lobe_core::{localbench, Config, Engine};
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::Path;

pub const DEMO_CONFIG: &str = include_str!("../../../config/demo.config.json");
const EXAMPLE_CONFIG: &str = include_str!("../../../config/lobe.config.example.json");
const MODELS_3090: &str = include_str!("../../../config/models.3090.json");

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
    if a.flags.contains_key("demo") {
        let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
        return Config::from_json(serde_json::from_str(DEMO_CONFIG)?, None, Some(ws.unwrap_or(&cwd)));
    }
    match Config::find(a.flags.get("config").map(String::as_str)) {
        Some(p) => Config::load(&p, ws),
        None => bail!("No lobe.config.json found. Run `lobe init` to create one, or add --demo to try it without models."),
    }
}

#[tokio::main]
async fn main() {
    if let Err(e) = real_main().await {
        eprintln!("{}", color("31", &format!("error: {e}")));
        std::process::exit(1);
    }
}

async fn real_main() -> Result<()> {
    let a = args();
    match a.cmd.as_str() {
        "init" => {
            let target = Path::new("lobe.config.json");
            if target.exists() && !a.flags.contains_key("force") {
                bail!("lobe.config.json already exists. Use --force to overwrite it.");
            }
            match a.flags.get("preset").map(String::as_str) {
                Some("3090") | Some("24gb") => {
                    std::fs::write(target, MODELS_3090)?;
                    println!("Created lobe.config.json with the 24 GB lineup (18 models). Next:\n  lobe models    see which are downloaded\n  lobe pull      download the missing Ollama ones (about 200 GB for all of them)");
                }
                Some(other) => bail!("Unknown preset {other}. Available: 3090"),
                None => {
                    std::fs::write(target, EXAMPLE_CONFIG)?;
                    println!("Created lobe.config.json. Edit the backends and models to match what you run, then try `lobe models`.\nFor a big ready-made lineup on a 24 GB card, use `lobe init --preset=3090 --force`.");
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
                println!("Not downloaded yet: {}. Run `lobe pull` to download the Ollama ones.", missing.join(", "));
            }
            let mut offline: Vec<&str> = cfg.models.iter().filter(|m| avail.get(&m.id).map(|s| s == "offline").unwrap_or(false)).map(|m| m.backend.as_str()).collect();
            offline.sort();
            offline.dedup();
            if !offline.is_empty() {
                println!("Backends not answering: {}. Start them, or set \"enabled\": false on their models.", offline.join(", "));
            }
        }
        "pull" => pull(&a).await?,
        "fit" => {
            let cfg = load_cfg(&a)?;
            let Some(id) = a.pos.first() else { bail!("Usage: lobe fit <model-id> [--ctx=N]") };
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
        "bench" => {
            if a.pos.first().map(String::as_str) != Some("import") || a.pos.len() < 2 {
                bail!("Usage: lobe bench import <results.json|results.csv>");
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
            serve::serve(engine, port).await?;
        }
        "run" => run(&a).await?,
        _ => {
            println!(
                "Lobe: a local-model brain that splits work across specialist models.

  lobe init [--preset=3090]       create lobe.config.json here
  lobe models                     list models with VRAM estimates
  lobe fit <model> [--ctx=N]      will it fit? longest context that fits
  lobe route [skill...]           show which model each kind of step goes to
  lobe bench import <file>        import LocalBench results as skill scores
  lobe pull [--only=a,b] [--yes]  download missing Ollama models
  lobe run \"task\" [--yes]         run a task in the terminal
  lobe serve [--port=7878]        open the UI in your browser

  Add --demo to any command to try it with a simulated GPU and scripted models.
  Desktop app: lobe-app [--demo]"
            );
        }
    }
    Ok(())
}

async fn run(a: &Args) -> Result<()> {
    let task = a.pos.join(" ");
    if task.trim().is_empty() {
        bail!("Usage: lobe run \"what to build\" [--demo] [--yes]");
    }
    let cfg = load_cfg(a)?;
    let engine = Engine::new(cfg, a.flags.contains_key("demo"));
    let yes = a.flags.contains_key("yes");
    let mut rx = engine.bus.subscribe();
    engine.start();
    let run_id = engine.start_run(&task)?["runId"].as_str().unwrap_or("").to_string();

    let final_state = loop {
        let e = match rx.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break "failed".to_string(),
        };
        let s = |k: &str| e[k].as_str().unwrap_or("").to_string();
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
            "repair" => println!("{}", color("33", &format!("  ↺ {} from {}: {}", if e["fixed"].as_bool().unwrap_or(false) { "fixed a bad reply" } else { "asked to retry" }, s("model"), s("error")))),
            "model" => println!("{}", color("2", &format!("  [{} {}{}]", s("id"), s("state"), e["gb"].as_f64().map(|g| format!(" {g:.1} GB")).unwrap_or_default()))),
            "check" => println!("{}{}", if e["ok"].as_bool().unwrap_or(false) { color("32", "  check passed: ") } else { color("31", "  check failed: ") }, s("command")),
            "note" => println!("{}", color("2", &format!("  note: {}", s("text")))),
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
    };

    let runs = engine.runs.lock().unwrap().clone();
    if let Some(r) = runs.iter().find(|r| r.id == run_id) {
        if let Some(b) = r.sandbox.branch().filter(|_| r.sandbox.is_worktree()) {
            println!("\nChanges are on branch {b}. Review with `git diff HEAD...{b}`, merge with `git merge --squash {b}`.");
        }
    }
    if final_state != "done" {
        std::process::exit(1);
    }
    Ok(())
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
