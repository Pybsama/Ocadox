//! `ocadox benchmark polyglot`: Ocadox on Aider's polyglot benchmark, run the
//! same way Aider runs it, so the score sits next to the published ones for
//! frontier models without calling any of them.
//!
//! The benchmark is 225 Exercism exercises in C++, Go, Java, JavaScript,
//! Python and Rust (github.com/Aider-AI/polyglot-benchmark). For each one:
//!   1. The agent gets the exercise's instructions and its solution files.
//!      It never sees the tests or the example solution: they're removed from
//!      its folder.
//!   2. The tests are put back and run with the language's test command.
//!   3. If they fail, the agent gets the test output and one more try.
//!
//! The headline is the percent passing after two tries (Aider's pass_rate_2);
//! the first-try rate is reported too.
//!
//! Results are written as each exercise finishes, so a long run can stop and
//! pick up where it left off.

use crate::engine::{Engine, RunOpts};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const REPO: &str = "https://github.com/Aider-AI/polyglot-benchmark.git";
pub const LANGUAGES: &[&str] = &["cpp", "go", "java", "javascript", "python", "rust"];
const TRIES: usize = 2;

/// Aider's wording, so the task is the same one the published models got.
const ADDENDUM: &str = "\n\n####\n\nUse the above instructions to modify the supplied files: {files}\nDon't change the names of existing functions or classes, as they may be referenced from other code like unit tests, etc.\nOnly use standard libraries, don't suggest installing any packages.\n";
const RETRY: &str = "\n\n####\n\nSee the testing errors above.\nThe tests are correct, don't try and change them.\nFix the code in {files} to resolve the errors.\n";

#[derive(Debug, Clone)]
pub struct Exercise {
    pub language: String,
    pub name: String,
    pub dir: PathBuf,
    pub solution: Vec<String>,
    pub tests: Vec<String>,
    pub instructions: String,
}

impl Exercise {
    pub fn key(&self) -> String {
        format!("{}/{}", self.language, self.name)
    }
}

/// Where the exercises live: ~/.ocadox/benchmarks/polyglot-benchmark.
pub fn home() -> PathBuf {
    let h = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    h.join(".ocadox").join("benchmarks").join("polyglot-benchmark")
}

/// Download the exercises once (a git clone; no code of yours is sent).
pub async fn fetch(dest: &Path) -> Result<()> {
    if dest.join("python").is_dir() {
        return Ok(());
    }
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p)?;
    }
    let r = crate::proc::run_str(&["git", "clone", "--depth", "1", "-q", REPO, &dest.to_string_lossy()], None, 600).await;
    if r.code != 0 {
        bail!("Couldn't download the benchmark: {}", r.err.trim());
    }
    Ok(())
}

/// Every exercise for these languages, in a stable order.
pub fn exercises(root: &Path, languages: &[String]) -> Result<Vec<Exercise>> {
    let mut out = vec![];
    for lang in languages {
        let base = root.join(lang).join("exercises").join("practice");
        let mut names: Vec<PathBuf> = std::fs::read_dir(&base).map_err(|_| anyhow!("{} has no {lang} exercises.", root.display()))?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        names.sort();
        for dir in names {
            let cfg: Value = std::fs::read_to_string(dir.join(".meta/config.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            let list = |k: &str| -> Vec<String> { cfg["files"][k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };
            let tests = list("test");
            let solution = list("solution");
            if tests.is_empty() || solution.is_empty() {
                continue;
            }
            let mut instructions = String::new();
            for f in ["introduction.md", "instructions.md", "instructions.append.md"] {
                if let Ok(t) = std::fs::read_to_string(dir.join(".docs").join(f)) {
                    instructions.push_str(&t);
                }
            }
            out.push(Exercise { language: lang.clone(), name: dir.file_name().unwrap_or_default().to_string_lossy().into_owned(), dir, solution, tests, instructions });
        }
    }
    Ok(out)
}

fn has(cmd: &str) -> bool {
    crate::proc::which(cmd).is_some()
}

/// Which languages this machine can test, and why not for the rest.
pub async fn toolchains() -> BTreeMap<String, Result<(), String>> {
    let py = crate::compare::py();
    let pytest = crate::proc::run_str(&[py, "-m", "pytest", "--version"], None, 30).await.code == 0;
    let mut m = BTreeMap::new();
    m.insert("python".into(), if pytest { Ok(()) } else { Err(format!("needs pytest: {py} -m pip install pytest")) });
    m.insert("rust".into(), if has("cargo") { Ok(()) } else { Err("needs Rust (cargo)".into()) });
    m.insert("go".into(), if has("go") { Ok(()) } else { Err("needs Go".into()) });
    m.insert("javascript".into(), if has("node") && has("npm") { Ok(()) } else { Err("needs Node.js and npm".into()) });
    m.insert("cpp".into(), if has("cmake") && (has("c++") || has("g++") || has("clang++") || has("cl")) { Ok(()) } else { Err("needs CMake and a C++ compiler".into()) });
    m.insert("java".into(), if has("java") { Ok(()) } else { Err("needs a Java JDK".into()) });
    m
}

/// The JavaScript exercises share one set of test packages, installed once.
pub async fn js_modules(root: &Path) -> Result<PathBuf> {
    let shared = root.join(".ocadox-npm");
    if shared.join("node_modules").join("jest").is_dir() {
        return Ok(shared.join("node_modules"));
    }
    std::fs::create_dir_all(&shared)?;
    let first = root.join("javascript/exercises/practice");
    let any = std::fs::read_dir(&first)?.flatten().map(|e| e.path()).find(|p| p.join("package.json").is_file()).ok_or_else(|| anyhow!("no JavaScript exercises"))?;
    for f in ["package.json", "babel.config.js", ".npmrc"] {
        let _ = std::fs::copy(any.join(f), shared.join(f));
    }
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let r = crate::proc::run_str(&[npm, "install", "--no-audit", "--no-fund", "--loglevel=error"], Some(&shared.to_string_lossy()), 900).await;
    if r.code != 0 {
        bail!("npm install for the JavaScript tests failed: {}", r.err.lines().last().unwrap_or(""));
    }
    Ok(shared.join("node_modules"))
}

fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        // A junction needs no admin rights, unlike a symlink.
        let st = crate::proc::no_window_std(&mut std::process::Command::new("cmd")).args(["/C", "mklink", "/J", &link.to_string_lossy(), &target.to_string_lossy()]).output()?;
        if st.status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(String::from_utf8_lossy(&st.stderr).to_string()))
        }
    }
}

fn copy_tree(from: &Path, to: &Path, skip: &dyn Fn(&str) -> bool, rel: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if skip(&r) {
            continue;
        }
        if e.path().is_dir() {
            copy_tree(&e.path(), &to.join(&name), skip, &r)?;
        } else {
            std::fs::copy(e.path(), to.join(&name))?;
        }
    }
    Ok(())
}

/// Put the tests back (in their checked form) and run them. Ok(None) means they passed.
pub async fn grade(ex: &Exercise, work: &Path, npm: Option<&Path>) -> Result<Option<String>> {
    let xtest = regex::Regex::new(r"\bxtest\(")?;
    let disabled = regex::Regex::new(r"@Disabled\([^)]*\)\s*\n")?;
    for t in &ex.tests {
        let to = work.join(t);
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut text = std::fs::read_to_string(ex.dir.join(t))?;
        // Turn on every test, as Aider does.
        if ex.language == "javascript" {
            text = xtest.replace_all(&text, "test(").into_owned();
        }
        if ex.language == "java" {
            text = disabled.replace_all(&text, "").into_owned();
        }
        std::fs::write(to, text)?;
    }
    let dir = work.to_string_lossy().into_owned();
    let argv: Vec<String> = match ex.language.as_str() {
        "python" => vec![crate::compare::py().into(), "-m".into(), "pytest".into(), "-q".into()],
        "rust" => vec!["cargo".into(), "test".into(), "--".into(), "--include-ignored".into()],
        "go" => vec!["go".into(), "test".into(), "./...".into()],
        "javascript" => {
            let nm = npm.ok_or_else(|| anyhow!("no test packages"))?;
            if !work.join("node_modules").exists() {
                link_dir(nm, &work.join("node_modules"))?;
            }
            vec!["node".into(), nm.join("jest/bin/jest.js").to_string_lossy().into_owned(), "./".into()]
        }
        "cpp" => {
            let b = crate::proc::run_str(&["cmake", "-S", ".", "-B", "build", "-DEXERCISM_RUN_ALL_TESTS=1"], Some(&dir), 300).await;
            if b.code != 0 {
                return Ok(Some(format!("{}{}", b.out, b.err)));
            }
            vec!["cmake".into(), "--build".into(), "build".into()]
        }
        "java" => vec![if cfg!(windows) { work.join("gradlew.bat").to_string_lossy().into_owned() } else { "./gradlew".into() }, "test".into(), "-q".into()],
        l => bail!("No test command for {l}."),
    };
    #[cfg(unix)]
    if ex.language == "java" {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(work.join("gradlew"), std::fs::Permissions::from_mode(0o755));
    }
    // Gradle downloads itself the first time it runs, so Java gets longer.
    let limit = if ex.language == "java" { 900 } else { 300 };
    let r = crate::proc::run(&argv, Some(&dir), Duration::from_secs(limit)).await;
    // Take the tests away again; the agent never works with them in its folder.
    for t in &ex.tests {
        let _ = std::fs::remove_file(work.join(t));
    }
    if r.code == 0 && !r.timed_out {
        return Ok(None);
    }
    let text = if r.timed_out { "Tests timed out!".to_string() } else { format!("{}{}", r.out, r.err) };
    // Timing numbers and paths only add noise, as in Aider's cleanup.
    let text = regex::Regex::new(r"\bin \d+\.\d+s\b")?.replace_all(&text, "").replace(&dir, &ex.name);
    let tail: String = text.chars().rev().take(8000).collect::<Vec<_>>().into_iter().rev().collect();
    Ok(Some(tail))
}

/// A fresh working folder: everything but the tests, the example solution and the docs.
fn prepare(ex: &Exercise) -> Result<PathBuf> {
    // The folder keeps the exercise's own name: the C++ build file reads it.
    let work = std::env::temp_dir().join(format!("ocadox-polyglot-{}-{:06x}", ex.language, rand::random::<u32>() & 0xffffff)).join(&ex.name);
    let tests = ex.tests.clone();
    copy_tree(&ex.dir, &work, &|r: &str| r.starts_with(".meta") || r.starts_with(".docs") || r.starts_with(".approaches") || r.starts_with(".articles") || tests.iter().any(|t| t == r), "")?;
    Ok(work)
}

async fn git(dir: &Path, args: &[&str]) {
    let mut v = vec!["git", "-c", "user.name=ocadox", "-c", "user.email=ocadox@localhost", "-c", "commit.gpgsign=false"];
    v.extend_from_slice(args);
    let _ = crate::proc::run_str(&v, Some(&dir.to_string_lossy()), 60).await;
}

/// One attempt by Ocadox's agent in `work`; its changes are kept in the folder.
async fn attempt(engine: &Arc<Engine>, work: &Path, prompt: &str, pins: &BTreeMap<String, String>, minutes: u64, attempts: u32) -> Result<Value> {
    let mut cfg = engine.cfg.read().unwrap().clone();
    let scores = cfg.state_dir().join("scores.json");
    cfg.workspace = work.to_string_lossy().into();
    cfg.path = None;
    cfg.checker.commands = vec![];
    // The tests are hidden from the model on purpose; don't let it find others.
    cfg.checker.detect = false;
    if scores.is_file() {
        let _ = std::fs::create_dir_all(cfg.state_dir());
        let _ = std::fs::copy(&scores, cfg.state_dir().join("scores.json"));
    }
    let e = Engine::new(cfg, engine.demo);
    e.start();
    e.refresh_availability().await;
    let run = e.start_run_opts(prompt, RunOpts { replay: true, checks: Some(vec![]), pins: pins.clone(), style: Some("agent".into()), attempts: Some(attempts), ..Default::default() })?;
    let deadline = Instant::now() + Duration::from_secs(minutes * 60 * attempts.max(1) as u64);
    while run.receipt.lock().unwrap().is_none() || run.active() {
        if Instant::now() > deadline {
            run.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let (merged, _) = run.sandbox.merge().await;
    run.sandbox.discard().await;
    git(work, &["add", "-A"]).await;
    git(work, &["commit", "-qm", "attempt", "--allow-empty"]).await;
    let receipt = run.receipt.lock().unwrap().clone().unwrap_or(json!({}));
    // The model whose work was kept (the winner, with several attempts).
    let model = run.board.lock().unwrap().steps.iter().rev().find(|s| s.kind == "code").and_then(|s| s.model.clone());
    Ok(json!({"model": model, "state": run.state(), "merged": merged, "error": *run.error.lock().unwrap(), "tokens": receipt["tokens_in"].as_u64().unwrap_or(0) + receipt["tokens_out"].as_u64().unwrap_or(0)}))
}

/// Run one exercise: up to two tries, graded by its real tests.
pub async fn one(engine: &Arc<Engine>, ex: &Exercise, pins: &BTreeMap<String, String>, minutes: u64, npm: Option<&Path>, best_of: u32) -> Value {
    let started = Instant::now();
    let work = match prepare(ex) {
        Ok(w) => w,
        Err(e) => return json!({"key": ex.key(), "language": ex.language, "exercise": ex.name, "outcomes": [], "error": e.to_string()}),
    };
    if !work.join(".git").exists() {
        git(&work, &["init", "-q"]).await;
    }
    // Build output and packages stay out of the agent's diff.
    let _ = std::fs::write(work.join(".gitignore"), "build/\ntarget/\nnode_modules\n.gradle/\n__pycache__/\n.pytest_cache/\n");
    git(&work, &["add", "-A"]).await;
    git(&work, &["commit", "-qm", "start"]).await;
    let files = ex.solution.join(" ");
    let mut prompt = format!("{}{}", ex.instructions, ADDENDUM.replace("{files}", &files));
    let mut outcomes = vec![];
    let mut attempts = vec![];
    let mut last_error = String::new();
    for _ in 0..TRIES {
        let a = attempt(engine, &work, &prompt, pins, minutes, best_of).await.unwrap_or_else(|e| json!({"error": e.to_string()}));
        let model = a["model"].as_str().map(String::from);
        attempts.push(a);
        // The hidden tests are the most honest score a model can get: they go
        // into its record, so routing prefers models that really pass.
        let record = |passed: bool| {
            if let Some(m) = &model {
                if !engine.demo {
                    engine.history.record(m, "code", passed);
                }
            }
        };
        match grade(ex, &work, npm).await {
            Ok(None) => {
                outcomes.push(true);
                record(true);
                break;
            }
            Ok(Some(errors)) => {
                outcomes.push(false);
                record(false);
                last_error = errors.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(200).collect();
                prompt = format!("{errors}{}", RETRY.replace("{files}", &files));
            }
            Err(e) => {
                outcomes.push(false);
                last_error = e.to_string();
                break;
            }
        }
    }
    let _ = std::fs::remove_dir_all(work.parent().unwrap_or(&work));
    json!({
        "key": ex.key(), "language": ex.language, "exercise": ex.name, "outcomes": outcomes,
        "seconds": started.elapsed().as_secs(), "attempts": attempts, "last_error": last_error,
    })
}

/// Percent passing within 1 and 2 tries, overall and per language.
pub fn summarize(results: &[Value]) -> Value {
    let mut by: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    for r in results {
        let o: Vec<bool> = r["outcomes"].as_array().map(|a| a.iter().map(|x| x == true).collect()).unwrap_or_default();
        let e = by.entry(r["language"].as_str().unwrap_or("?").to_string()).or_default();
        e.0 += 1;
        if o.first() == Some(&true) {
            e.1 += 1;
        }
        if o.contains(&true) {
            e.2 += 1;
        }
    }
    let pct = |n: usize, d: usize| if d == 0 { 0.0 } else { (n as f64 * 1000.0 / d as f64).round() / 10.0 };
    let total = by.values().fold((0, 0, 0), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2));
    json!({
        "exercises": total.0, "pass_rate_1": pct(total.1, total.0), "pass_rate_2": pct(total.2, total.0),
        "languages": by.iter().map(|(l, v)| (l.clone(), json!({"exercises": v.0, "pass_rate_1": pct(v.1, v.0), "pass_rate_2": pct(v.2, v.0)}))).collect::<serde_json::Map<_, _>>(),
    })
}

pub fn table(summary: &Value) -> String {
    let row = |name: &str, v: &Value| format!("{name:<12} {:>9} {:>9.1}% {:>12.1}%\n", v["exercises"].as_u64().unwrap_or(0), v["pass_rate_1"].as_f64().unwrap_or(0.0), v["pass_rate_2"].as_f64().unwrap_or(0.0));
    let mut s = format!("{:<12} {:>9} {:>10} {:>13}\n", "Language", "Exercises", "First try", "After 2 tries");
    for (l, v) in summary["languages"].as_object().into_iter().flatten() {
        s += &row(l, v);
    }
    s += &row("Total", summary);
    s
}

pub struct Options {
    pub languages: Vec<String>,
    pub limit: Option<usize>,
    pub model: Option<String>,
    pub minutes: u64,
    pub fresh: bool,
    /// Best-of-N per try. The agent can't see the tests, so with no checks a
    /// judge model picks between attempts: the tests stay hidden, as Aider's rules need.
    pub attempts: u32,
}

/// The whole benchmark, writing results as it goes; reruns pick up where it stopped.
pub async fn run(engine: &Arc<Engine>, root: &Path, o: &Options, progress: impl Fn(&Value, usize, usize)) -> Result<Value> {
    let mut list = exercises(root, &o.languages)?;
    if let Some(n) = o.limit {
        // The first n of each language, so a short run still covers every language.
        let mut per: BTreeMap<String, usize> = BTreeMap::new();
        list.retain(|e| {
            let c = per.entry(e.language.clone()).or_default();
            *c += 1;
            *c <= n
        });
    }
    let dir = engine.cfg.read().unwrap().state_dir().join("benchmarks");
    std::fs::create_dir_all(&dir)?;
    let log = dir.join("polyglot.jsonl");
    if o.fresh && log.exists() {
        let _ = std::fs::rename(&log, dir.join(format!("polyglot-{}.jsonl", crate::now_secs() as u64)));
    }
    let mut done: Vec<Value> = std::fs::read_to_string(&log).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let npm = if list.iter().any(|e| e.language == "javascript") { Some(js_modules(root).await?) } else { None };
    let mut pins = BTreeMap::new();
    if let Some(m) = &o.model {
        engine.model(m)?;
        pins.insert("code".to_string(), m.clone());
    }
    let total = list.len();
    for (i, ex) in list.iter().enumerate() {
        if stopping() {
            break;
        }
        if done.iter().any(|d| d["key"] == ex.key().as_str()) {
            continue;
        }
        let r = one(engine, ex, &pins, o.minutes, npm.as_deref(), o.attempts).await;
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log) {
            let _ = writeln!(f, "{r}");
        }
        progress(&r, i + 1, total);
        done.push(r);
    }
    let keys: Vec<String> = list.iter().map(|e| e.key()).collect();
    let mine: Vec<Value> = done.into_iter().filter(|d| d["key"].as_str().map(|k| keys.iter().any(|x| x == k)).unwrap_or(false)).collect();
    let summary = summarize(&mine);
    let hw = engine.monitor.last();
    let report = json!({
        "benchmark": "aider-polyglot", "at": crate::now_secs() as u64, "summary": summary,
        "gpu": hw["gpu"]["name"], "vram_gb": hw["gpu"]["vram_total_gb"],
        "models": engine.cfg.read().unwrap().models.iter().filter(|m| m.enabled).map(|m| m.model.clone()).collect::<Vec<_>>(),
        "pinned": o.model, "attempts": o.attempts, "complete": mine.len() == 225,
    });
    std::fs::write(dir.join("polyglot-latest.json"), serde_json::to_string_pretty(&report)?)?;
    Ok(report)
}

// ---- From the app: start, stop, progress --------------------------------------------------

static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the app shows before a run: which languages can be tested here,
/// whether the exercises are downloaded, how far the last run got.
pub async fn status(engine: &Engine) -> Value {
    let root = home();
    let tools = toolchains().await;
    let dir = engine.cfg.read().unwrap().state_dir().join("benchmarks");
    let done: Vec<Value> = std::fs::read_to_string(dir.join("polyglot.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let latest: Value = std::fs::read_to_string(dir.join("polyglot-latest.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    json!({
        "downloaded": root.join("python").is_dir(), "path": root.to_string_lossy(),
        "languages": LANGUAGES.iter().map(|l| json!({"language": l, "ok": tools.get(*l).map(|r| r.is_ok()).unwrap_or(false), "why": tools.get(*l).and_then(|r| r.clone().err())})).collect::<Vec<_>>(),
        "running": RUNNING.load(std::sync::atomic::Ordering::SeqCst),
        "done": done.len(), "so_far": summarize(&done), "latest": latest,
    })
}

/// Start a run in the background; progress arrives as "benchmark" events.
pub fn start(engine: &Arc<Engine>, o: Options) -> Result<()> {
    if RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        bail!("A benchmark is already running.");
    }
    STOP.store(false, std::sync::atomic::Ordering::SeqCst);
    let me = engine.clone();
    tokio::spawn(async move {
        let bus = me.bus.clone();
        let root = home();
        let result = async {
            bus.emit(json!({"type": "benchmark", "phase": "download"}));
            fetch(&root).await?;
            let tools = toolchains().await;
            let langs: Vec<String> = o.languages.iter().filter(|l| tools.get(l.as_str()).map(|r| r.is_ok()).unwrap_or(false)).cloned().collect();
            if langs.is_empty() {
                bail!("None of the chosen languages can be tested on this computer.");
            }
            let o = Options { languages: langs, ..o };
            run(&me, &root, &o, |r, i, n| {
                bus.emit(json!({"type": "benchmark", "phase": "progress", "result": r, "index": i, "total": n}));
            })
            .await
        }
        .await;
        RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
        match result {
            Ok(report) => bus.emit(json!({"type": "benchmark", "phase": "done", "report": report, "stopped": STOP.load(std::sync::atomic::Ordering::SeqCst)})),
            Err(e) => bus.emit(json!({"type": "benchmark", "phase": "error", "error": e.to_string()})),
        }
    });
    Ok(())
}

/// Stop after the exercise that's running; a later run picks up from there.
pub fn stop() {
    STOP.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn stopping() -> bool {
    STOP.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_counts_tries() {
        let r = vec![
            json!({"language": "python", "outcomes": [true]}),
            json!({"language": "python", "outcomes": [false, true]}),
            json!({"language": "rust", "outcomes": [false, false]}),
            json!({"language": "rust", "outcomes": [false]}),
        ];
        let s = summarize(&r);
        assert_eq!(s["exercises"], 4);
        assert_eq!(s["pass_rate_1"], 25.0);
        assert_eq!(s["pass_rate_2"], 50.0);
        assert_eq!(s["languages"]["python"]["pass_rate_2"], 100.0);
        assert!(table(&s).contains("Total"));
    }
}
