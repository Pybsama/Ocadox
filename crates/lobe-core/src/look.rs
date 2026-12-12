//! Lets Lobe see what it built.
//!
//! After a coding step that touches UI files, the page is opened in a hidden
//! Chrome or Edge, screenshotted, and shown to the best available vision
//! model together with the step's goal and any mockup images in the plan. If
//! the reviewer finds problems, they go back to the same coder as a fix
//! step, for up to `look.max_rounds` rounds.

use crate::board::Step;
use crate::config::LookSpec;
use crate::engine::Engine;
use crate::run::Run;
use crate::{proc, repair, specialist};
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const UI_EXTS: [&str; 10] = ["html", "htm", "css", "jsx", "tsx", "vue", "svelte", "astro", "php", "twig"];
const IMAGE_EXTS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];

fn ext(f: &str) -> String {
    Path::new(f).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Does this step change something you'd look at?
pub fn is_ui_step(step: &Step) -> bool {
    step.kind == "code" && step.files.iter().any(|f| UI_EXTS.contains(&ext(f).as_str()))
}

/// Find Chrome, Chromium or Edge.
pub fn find_browser(spec: &LookSpec) -> Option<String> {
    if let Some(b) = &spec.browser {
        return Some(b.clone());
    }
    for name in ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "chrome", "msedge", "microsoft-edge"] {
        if let Some(p) = proc::which(name) {
            return Some(p);
        }
    }
    let fixed = [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ];
    fixed.iter().find(|p| Path::new(p).is_file()).map(|p| p.to_string())
}

/// What to open: the configured URL, else the first HTML file the step
/// touched, else an index.html near the files it touched.
pub fn target(spec: &LookSpec, root: &str, step: &Step) -> Option<String> {
    if let Some(u) = &spec.url {
        return Some(u.clone());
    }
    let root = Path::new(root);
    let html = step.files.iter().find(|f| matches!(ext(f).as_str(), "html" | "htm")).map(|f| root.join(f));
    let near = || {
        step.files.iter().filter_map(|f| root.join(f).parent().map(Path::to_path_buf)).chain([root.to_path_buf()]).map(|d| d.join("index.html")).find(|p| p.is_file())
    };
    let file = html.filter(|p| p.is_file()).or_else(near)?;
    Some(file_url(&file))
}

fn file_url(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

/// Screenshot `url` at width×height with a headless browser. Returns PNG bytes.
pub async fn screenshot(browser: &str, url: &str, width: u32, height: u32, out: &Path) -> Result<Vec<u8>> {
    let profile = std::env::temp_dir().join(format!("lobe-look-{:08x}", rand::random::<u32>()));
    let mut argv = vec![
        browser.to_string(),
        "--headless=new".into(),
        "--disable-gpu".into(),
        "--hide-scrollbars".into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        format!("--user-data-dir={}", profile.display()),
        format!("--window-size={width},{height}"),
        "--virtual-time-budget=4000".into(),
        format!("--screenshot={}", out.display()),
    ];
    if cfg!(unix) && std::env::var("USER").map(|u| u == "root").unwrap_or(false) {
        argv.push("--no-sandbox".into());
    }
    argv.push(url.to_string());
    let _ = std::fs::remove_file(out);
    let r = proc::run(&argv, None, Duration::from_secs(60)).await;
    let _ = std::fs::remove_dir_all(&profile);
    match std::fs::read(out) {
        Ok(b) if !b.is_empty() => Ok(b),
        _ => bail!("The browser didn't produce a screenshot (exit {}). {}", r.code, r.err.lines().last().unwrap_or("")),
    }
}

fn data_url(png: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))
}

/// Mockups: image files named anywhere in the plan.
fn mockups(run: &Run) -> Vec<(String, Vec<u8>)> {
    let root = run.sandbox.root();
    let files: Vec<String> = run.board.lock().unwrap().steps.iter().flat_map(|s| s.files.clone()).collect();
    let mut out = vec![];
    for f in files {
        if IMAGE_EXTS.contains(&ext(&f).as_str()) && out.iter().all(|(n, _): &(String, Vec<u8>)| *n != f) {
            if let Ok(b) = std::fs::read(Path::new(&root).join(&f)) {
                if b.len() < 6_000_000 {
                    out.push((f, b));
                }
            }
        }
    }
    out.truncate(2);
    out
}

pub struct Review {
    pub ok: bool,
    pub issues: Vec<(String, String)>,
}

async fn review(engine: &Engine, run: &Arc<Run>, step: &Step, shots: &[(String, Vec<u8>)], round: u32) -> Result<(Review, String)> {
    let route = engine.router.route_with("vision", &run.pins)?;
    let model = engine.model(&route.model)?;
    if !model.vision {
        bail!("No vision model is available to look at the result.");
    }
    engine.bus.emit(json!({"type": "route", "runId": run.id, "stepId": format!("{}-look{round}", step.id), "kind": "vision", "model": route.model, "reason": format!("{} (looking at the result)", route.reason), "candidates": route.candidates}));

    let mocks = mockups(run);
    let mut parts = vec![json!({"type": "text", "text": format!(
        "Task: {}\nThis step's goal: {}\nFiles: {}\n\n{}The screenshots below show the page as it renders now{}.\n\nList only real, visible problems: broken or overlapping layout, unreadable text, missing elements the goal asks for, clear mismatches with the mockup. Ignore taste. For each problem give the fix in one sentence a coder can act on.\nReply with JSON only: {{\"ok\": true|false, \"issues\": [{{\"problem\": \"...\", \"fix\": \"...\"}}]}}",
        run.task, step.goal, step.files.join(", "),
        if mocks.is_empty() { String::new() } else { format!("The first {} image(s) are the target mockup ({}).\n", mocks.len(), mocks.iter().map(|m| m.0.as_str()).collect::<Vec<_>>().join(", ")) },
        if shots.len() > 1 { " at desktop and phone widths" } else { "" },
    )})];
    for (name, bytes) in mocks.iter().chain(shots.iter()) {
        let mime = match ext(name).as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            _ => "image/png",
        };
        parts.push(json!({"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))}}));
    }
    let schema = json!({
        "type": "object",
        "properties": {"ok": {"type": "boolean"}, "issues": {"type": "array", "items": {"type": "object", "properties": {"problem": {"type": "string"}, "fix": {"type": "string"}}, "required": ["problem", "fix"]}}},
        "required": ["ok", "issues"],
    });
    let msgs = vec![
        json!({"role": "system", "content": "[[lobe:look]] You review rendered user interfaces for a team of coding models. Be specific and brief."}),
        json!({"role": "user", "content": parts}),
    ];
    engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await?;
    let r = engine.chat_streaming(&model, &msgs, Some(schema), &run.id, &format!("{}-look{round}", step.id)).await;
    engine.scheduler.release(&route.model);
    let j = repair::json(&r?.text).map_err(|e| anyhow!("The vision model's review couldn't be read: {e}"))?.value;
    let issues: Vec<(String, String)> = j["issues"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|i| Some((i["problem"].as_str()?.to_string(), i["fix"].as_str().unwrap_or("").to_string())))
                .take(6)
                .collect()
        })
        .unwrap_or_default();
    let ok = j["ok"].as_bool().unwrap_or(issues.is_empty()) || issues.is_empty();
    Ok((Review { ok, issues }, route.model))
}

/// Look at a finished UI step and have it fixed until the reviewer is happy
/// or the rounds run out. Never fails the run: problems become notes.
pub async fn look_and_fix(engine: &Arc<Engine>, run: &Arc<Run>, step: &Step) {
    let spec = engine.cfg.read().unwrap().look.clone();
    if !spec.enabled || !is_ui_step(step) {
        return;
    }
    let note = |t: String| engine.bus.emit(json!({"type": "note", "runId": run.id, "text": t}));
    if !engine.router.route("vision").map(|r| engine.model(&r.model).map(|m| m.vision).unwrap_or(false)).unwrap_or(false) {
        note("No vision model is available, so nobody looked at the result. Turn one on to get visual checks.".into());
        return;
    }
    let Some(browser) = find_browser(&spec) else {
        note("Couldn't find Chrome, Chromium or Edge to screenshot the result. Install one, or set look.browser in the config.".into());
        return;
    };
    let dir: PathBuf = engine.cfg.read().unwrap().state_dir().join("looks").join(&run.id);
    let _ = std::fs::create_dir_all(&dir);

    for round in 1..=spec.max_rounds.max(1) {
        if run.check_stopped().is_err() {
            return;
        }
        let Some(url) = target(&spec, &run.sandbox.root(), step) else {
            note(format!("Nothing to open for {}: no HTML file in the step and no look.url set.", step.id));
            return;
        };
        let mut shots = vec![];
        let mut sizes = vec![("desktop", spec.width, spec.height)];
        if spec.mobile {
            sizes.push(("phone", 390, 844));
        }
        for (label, w, h) in sizes {
            let out = dir.join(format!("{}-{round}-{label}.png", step.id));
            match screenshot(&browser, &url, w, h, &out).await {
                Ok(b) => shots.push((format!("{label}.png"), b)),
                Err(e) => {
                    note(format!("Couldn't screenshot {url}: {e}"));
                    return;
                }
            }
        }
        let (rev, reviewer) = match review(engine, run, step, &shots, round).await {
            Ok(x) => x,
            Err(e) => {
                note(e.to_string());
                return;
            }
        };
        engine.bus.emit(json!({
            "type": "look", "runId": run.id, "stepId": step.id, "round": round, "model": reviewer, "url": url,
            "ok": rev.ok, "issues": rev.issues.iter().map(|(p, f)| json!({"problem": p, "fix": f})).collect::<Vec<_>>(),
            "image": data_url(&shots[0].1),
        }));
        if rev.ok {
            return;
        }
        if round == spec.max_rounds.max(1) {
            note(format!("The vision check still sees {} problem(s) in {} after {round} round(s). They're listed in the activity.", rev.issues.len(), step.id));
            return;
        }
        // Hand the problems back to the coder that built it.
        let list: String = rev.issues.iter().map(|(p, f)| format!("\n- {p} Fix: {f}")).collect();
        let fix = Step {
            id: format!("{}-fix{round}", step.id),
            kind: "code".into(),
            goal: format!("Fix these visual problems the reviewer saw in the rendered page:{list}"),
            files: step.files.clone(),
            depends_on: vec![],
            status: "working".into(),
            model: step.model.clone(),
            adapter: step.adapter.clone(),
            reason: Some("Visual fix by the step's own coder".into()),
            summary: None,
            checkpoint: None,
        };
        run.board.lock().unwrap().set_step(fix.clone());
        let model = fix.model.clone().unwrap_or_default();
        let r = match engine.scheduler.acquire(&model, fix.adapter.as_deref()).await {
            Ok(()) => {
                let r = specialist::work(engine, run, &fix).await;
                engine.scheduler.release(&model);
                r
            }
            Err(e) => Err(e),
        };
        let mut done = fix.clone();
        match r {
            Ok(s) => {
                done.status = "done".into();
                done.summary = Some(s);
                done.checkpoint = run.sandbox.checkpoint(&format!("lobe {} ({model}): visual fixes", done.id)).await;
            }
            Err(e) => {
                done.status = "failed".into();
                done.summary = Some(e.to_string());
                run.board.lock().unwrap().set_step(done);
                return;
            }
        }
        run.board.lock().unwrap().set_step(done);
    }
}
