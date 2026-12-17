//! Lets Ocadox see what it built.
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
    let profile = std::env::temp_dir().join(format!("ocadox-look-{:08x}", rand::random::<u32>()));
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
    /// 0–100: how good it looks and how closely it follows the brief and mockup.
    pub score: Option<f64>,
}

/// Can Ocadox look at pages right now? Returns the browser to use.
pub fn can_look(engine: &Engine) -> Option<String> {
    let spec = engine.cfg.read().unwrap().look.clone();
    if !spec.enabled {
        return None;
    }
    let vision = engine.router.route("vision").map(|r| engine.model(&r.model).map(|m| m.vision).unwrap_or(false)).unwrap_or(false);
    if !vision {
        return None;
    }
    find_browser(&spec)
}

/// What the vision check saw.
pub struct Capture {
    pub url: String,
    /// (label, png) in order.
    pub shots: Vec<(String, Vec<u8>)>,
    /// Console errors, uncaught exceptions and failed loads.
    pub errors: Vec<String>,
    /// What happened in each flow.
    pub notes: Vec<String>,
}

/// Screenshot what `step` built in the worktree at `root`: desktop, phone if
/// configured, and each flow in `look.flows`. Uses a real browser session
/// (console errors included); falls back to plain screenshots if that fails.
pub async fn capture(spec: &LookSpec, browser: &str, root: &str, step: &Step, dir: &Path, tag: &str) -> Result<Capture> {
    let Some(url) = target(spec, root, step) else {
        bail!("Nothing to open for {}: no HTML file in the step and no look.url set.", step.id);
    };
    match capture_live(spec, browser, root, &url, dir, tag).await {
        Ok(c) => return Ok(c),
        Err(e) => eprintln!("ocadox: live browser capture failed, using plain screenshots: {e}"),
    }
    let mut shots = vec![];
    let mut sizes = vec![("desktop", spec.width, spec.height)];
    if spec.mobile {
        sizes.push(("phone", 390, 844));
    }
    for (label, w, h) in sizes {
        let out = dir.join(format!("{tag}-{label}.png"));
        let b = screenshot(browser, &url, w, h, &out).await.map_err(|e| anyhow!("Couldn't screenshot {url}: {e}"))?;
        shots.push((format!("{label}.png"), b));
    }
    Ok(Capture { url, shots, errors: vec![], notes: vec![] })
}

async fn capture_live(spec: &LookSpec, browser: &str, root: &str, url: &str, dir: &Path, tag: &str) -> Result<Capture> {
    let mut s = crate::browser::Session::start(browser, root, spec.width, spec.height).await?;
    let r = async {
        s.navigate(url).await?;
        let mut shots = vec![("desktop.png".to_string(), s.screenshot().await?)];
        if spec.mobile {
            s.resize(390, 844, true).await?;
            shots.push(("phone.png".into(), s.screenshot().await?));
            s.resize(spec.width, spec.height, false).await?;
        }
        let mut notes = vec![];
        for f in &spec.flows {
            s.navigate(url).await?;
            let before = shots.len();
            let out = crate::browser::run_actions(&mut s, &f.steps).await;
            for (label, png) in out.shots {
                shots.push((format!("{}: {label}", f.name), png));
            }
            if shots.len() == before {
                shots.push((format!("{}: end", f.name), s.screenshot().await?));
            }
            notes.push(format!("Flow \"{}\": {}", f.name, out.log.join("; ")));
        }
        let mut errors = s.errors.clone();
        errors.dedup();
        anyhow::Ok(Capture { url: url.to_string(), shots, errors, notes })
    }
    .await;
    s.close().await;
    let c = r?;
    for (i, (label, png)) in c.shots.iter().enumerate() {
        let safe: String = label.chars().map(|ch| if ch.is_alphanumeric() { ch } else { '-' }).collect();
        let _ = std::fs::write(dir.join(format!("{tag}-{i}-{safe}.png")), png);
    }
    Ok(c)
}

/// The brief and reference images, as message parts, plus a sentence saying what they are.
fn design_parts(engine: &Engine) -> (String, Vec<serde_json::Value>) {
    let mut text = String::new();
    let mut parts = vec![];
    if let Some(b) = crate::design::brief(engine) {
        text.push_str(&format!("The project's design brief:\n<design-brief>\n{b}\n</design-brief>\n"));
    }
    let refs = crate::design::images(engine);
    if !refs.is_empty() {
        text.push_str(&format!("The next {} image(s) are the project's style references ({}). Match their look, not their content.\n", refs.len(), refs.iter().map(|r| r.0.as_str()).collect::<Vec<_>>().join(", ")));
        for (n, b) in &refs {
            parts.push(json!({"type": "image_url", "image_url": {"url": crate::design::data_url(n, b)}}));
        }
    }
    (text, parts)
}

fn score_of(j: &serde_json::Value) -> Option<f64> {
    j["score"].as_f64().map(|s| if s <= 1.0 && s > 0.0 { s * 100.0 } else { s }).map(|s| s.clamp(0.0, 100.0))
}

async fn review(engine: &Engine, run: &Arc<Run>, step: &Step, cap: &Capture, round: u32) -> Result<(Review, String)> {
    let shots = &cap.shots;
    let route = engine.router.route_with("vision", &run.pins)?;
    let model = engine.model(&route.model)?;
    if !model.vision {
        bail!("No vision model is available to look at the result.");
    }
    engine.bus.emit(json!({"type": "route", "runId": run.id, "stepId": format!("{}-look{round}", step.id), "kind": "vision", "model": route.model, "reason": format!("{} (looking at the result)", route.reason), "candidates": route.candidates}));

    let mocks = mockups(run);
    let (design, refs) = design_parts(engine);
    let taste = if design.is_empty() {
        "Ignore taste."
    } else {
        "Also list clear departures from the design brief and style references (wrong colors, fonts, spacing, layout)."
    };
    let mut parts = vec![json!({"type": "text", "text": format!(
        "Task: {}\nThis step's goal: {}\nFiles: {}\n\n{design}{}After those, the screenshots show the page as it renders now{}.{}\n\nList only real, visible problems: broken or overlapping layout, unreadable text, missing elements the goal asks for, clear mismatches with the mockup, flows that don't work, console errors. {taste} For each problem give the fix in one sentence a coder can act on.\nAlso give a score from 0 to 100 for how finished and well-designed the page looks{}.\nReply with JSON only: {{\"ok\": true|false, \"score\": 0-100, \"issues\": [{{\"problem\": \"...\", \"fix\": \"...\"}}]}}",
        run.task, step.goal, step.files.join(", "),
        if mocks.is_empty() { String::new() } else { format!("The next {} image(s) are the target mockup ({}).\n", mocks.len(), mocks.iter().map(|m| m.0.as_str()).collect::<Vec<_>>().join(", ")) },
        if shots.len() > 1 { format!(", in this order: {}", shots.iter().map(|s| s.0.trim_end_matches(".png")).collect::<Vec<_>>().join("; ")) } else { String::new() },
        {
            let mut extra = String::new();
            if !cap.notes.is_empty() {
                extra.push_str(&format!("\n\nClicking through:\n- {}", cap.notes.join("\n- ")));
            }
            if !cap.errors.is_empty() {
                extra.push_str(&format!("\n\nThe browser console reported:\n- {}", cap.errors.iter().take(12).cloned().collect::<Vec<_>>().join("\n- ")));
            }
            extra
        },
        if design.is_empty() && mocks.is_empty() { "" } else { " and how closely it follows the brief, references and mockup" },
    )})];
    parts.extend(refs);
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
        "properties": {"ok": {"type": "boolean"}, "score": {"type": "number"}, "issues": {"type": "array", "items": {"type": "object", "properties": {"problem": {"type": "string"}, "fix": {"type": "string"}}, "required": ["problem", "fix"]}}},
        "required": ["ok", "issues"],
    });
    let msgs = vec![
        json!({"role": "system", "content": "[[ocadox:look]] You review rendered user interfaces for a team of coding models. Be specific and brief."}),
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
    Ok((Review { ok, issues, score: score_of(&j) }, route.model))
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
    let Some(browser) = can_look(engine) else {
        note("Couldn't find Chrome, Chromium or Edge to screenshot the result. Install one, or set look.browser in the config.".into());
        return;
    };
    let dir: PathBuf = engine.cfg.read().unwrap().state_dir().join("looks").join(&run.id);
    let _ = std::fs::create_dir_all(&dir);

    for round in 1..=spec.max_rounds.max(1) {
        if run.check_stopped().is_err() {
            return;
        }
        let cap = match capture(&spec, &browser, &run.sandbox.root(), step, &dir, &format!("{}-{round}", step.id)).await {
            Ok(x) => x,
            Err(e) => {
                note(e.to_string());
                return;
            }
        };
        let (url, shots) = (cap.url.clone(), cap.shots.clone());
        let (rev, reviewer) = match review(engine, run, step, &cap, round).await {
            Ok(x) => x,
            Err(e) => {
                note(e.to_string());
                return;
            }
        };
        if let Some(s) = rev.score {
            run.look_scores.lock().unwrap().insert(step.id.clone(), s);
        }
        engine.bus.emit(json!({
            "type": "look", "runId": run.id, "stepId": step.id, "round": round, "model": reviewer, "url": url,
            "ok": rev.ok, "score": rev.score, "console": cap.errors, "flows": cap.notes, "issues": rev.issues.iter().map(|(p, f)| json!({"problem": p, "fix": f})).collect::<Vec<_>>(),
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
            temperature: step.temperature,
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
                done.checkpoint = run.sandbox.checkpoint(&format!("ocadox {} ({model}): visual fixes", done.id)).await;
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

/// Visual tournament judging: show the vision model every entrant's page
/// (with the brief, references and mockup) and get a score for each.
/// Returns (scores in entrant order, index of the best, why, reviewer).
pub async fn compare(engine: &Arc<Engine>, run: &Arc<Run>, step: &Step, shots: &[Vec<u8>]) -> Result<(Vec<f64>, usize, String, String)> {
    let route = engine.router.route_with("vision", &run.pins)?;
    let model = engine.model(&route.model)?;
    if !model.vision {
        bail!("No vision model is available to compare the pages.");
    }
    let mocks = mockups(run);
    let (design, refs) = design_parts(engine);
    let mut parts = vec![json!({"type": "text", "text": format!(
        "Task: {}\nThis step's goal: {}\n\n{design}{}After those come {} screenshots, one per attempt at this step, in order (attempt 1 first).\n\nScore each attempt from 0 to 100 for how finished and well-designed it looks{}. Broken layout, unreadable text or missing elements score low. Then pick the best.\nReply with JSON only: {{\"scores\": [one number per attempt], \"winner\": <attempt number>, \"why\": \"one sentence\"}}",
        run.task, step.goal,
        if mocks.is_empty() { String::new() } else { format!("The next {} image(s) are the target mockup.\n", mocks.len()) },
        shots.len(),
        if design.is_empty() && mocks.is_empty() { "" } else { " and how closely it follows the brief, references and mockup" },
    )})];
    parts.extend(refs);
    for (n, b) in &mocks {
        parts.push(json!({"type": "image_url", "image_url": {"url": crate::design::data_url(n, b)}}));
    }
    for b in shots {
        parts.push(json!({"type": "image_url", "image_url": {"url": data_url(b)}}));
    }
    let msgs = vec![
        json!({"role": "system", "content": "[[ocadox:pick]] You compare rendered user interfaces and pick the best one. Be decisive and specific."}),
        json!({"role": "user", "content": parts}),
    ];
    engine.bus.emit(json!({"type": "route", "runId": run.id, "stepId": format!("{}-pick", step.id), "kind": "vision", "model": route.model, "reason": format!("{} (comparing the pages)", route.reason), "candidates": route.candidates}));
    engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await?;
    let r = engine.chat_streaming(&model, &msgs, None, &run.id, &format!("{}-pick", step.id)).await;
    engine.scheduler.release(&route.model);
    let j = repair::json(&r?.text).map(|p| p.value).unwrap_or(json!({}));
    let mut scores: Vec<f64> = j["scores"].as_array().map(|a| a.iter().map(|x| score_of(&json!({"score": x})).unwrap_or(0.0)).collect()).unwrap_or_default();
    scores.resize(shots.len(), 0.0);
    let by_score = scores.iter().enumerate().max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal)).map(|x| x.0).unwrap_or(0);
    let win = j["winner"].as_u64().map(|w| w as usize).filter(|w| *w >= 1 && *w <= shots.len()).map(|w| w - 1).unwrap_or(by_score);
    Ok((scores, win, j["why"].as_str().unwrap_or("it looked best").to_string(), route.model))
}
