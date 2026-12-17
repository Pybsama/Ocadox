//! Head to head: `ocadox compare`.
//!
//! Runs the same small tasks through Ocadox and through other agents (Aider,
//! OpenCode, anything with a command line), each in a fresh copy of the
//! starting files, with nobody watching. Then it adds tests the agents never
//! saw and runs them. The result is a table you can publish, measured on your
//! hardware with your models.
//!
//! A suite is a folder with one subfolder per task:
//!   task.md     what to do
//!   check.txt   the command that decides pass or fail (default: run the tests)
//!   files/      the starting files
//!   hidden/     tests copied in only after the agent has finished
//! With no folder given, a built-in suite of five Python tasks is used.

use crate::engine::{Engine, RunOpts};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Task {
    pub name: String,
    pub task: String,
    pub check: String,
    pub files: Vec<(String, String)>,
    pub hidden: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct Agent {
    pub name: String,
    /// None for Ocadox itself; otherwise a command with {task} and {dir}.
    pub command: Option<String>,
}

/// Command lines for agents people are likely to have.
pub const KNOWN: &[(&str, &str)] = &[
    ("aider", "aider --yes-always --no-auto-commits --no-check-update --message {task}"),
    ("opencode", "opencode run {task}"),
    ("goose", "goose run --text {task}"),
];

pub fn agent(name: &str, custom: Option<&str>) -> Result<Agent> {
    if name == "ocadox" {
        return Ok(Agent { name: "ocadox".into(), command: None });
    }
    let cmd = custom.map(String::from).or_else(|| KNOWN.iter().find(|k| k.0 == name).map(|k| k.1.to_string()));
    match cmd {
        Some(c) => Ok(Agent { name: name.into(), command: Some(c) }),
        None => bail!("I don't know how to run {name}. Give its command with --agent-{name}=\"its-command {{task}}\"."),
    }
}

/// Is a real Python 3 there? On Windows, "python" is often the Microsoft
/// Store shortcut, which exits without running anything.
pub async fn python_ok() -> anyhow::Result<String> {
    let r = crate::proc::run_str(&[py(), "--version"], None, 20).await;
    let v = format!("{}{}", r.out, r.err).trim().to_string();
    if r.code == 0 && v.starts_with("Python 3") {
        return Ok(v);
    }
    if cfg!(windows) {
        bail!("The practice tasks are checked with Python, and `python` here isn't a working Python 3 (it's often the Microsoft Store shortcut). Install Python 3 from python.org and tick \"Add python.exe to PATH\", then turn off the python.exe and python3.exe entries in Settings > Apps > Advanced app settings > App execution aliases, and open a new terminal.");
    }
    bail!("The practice tasks are checked with Python 3, and `{}` didn't run ({v}). Install Python 3, or run a few of your own tasks first.", py())
}

/// One line on why a task failed, from what the run and the check said.
pub fn why(r: &Value) -> String {
    let a = &r["agent_info"];
    if let Some(e) = a["error"].as_str().filter(|e| !e.is_empty()) {
        if a["state"].as_str().map(|s| s != "done").unwrap_or(true) {
            return format!("the run ended {}: {e}", a["state"].as_str().unwrap_or("early"));
        }
    }
    if let Some(s) = a["state"].as_str().filter(|s| *s != "done") {
        return format!("the run ended {s}");
    }
    if a["merged"] == false {
        return format!("its changes couldn't be applied: {}", a["merge_message"].as_str().unwrap_or(""));
    }
    let out = r["check_output"].as_str().unwrap_or("");
    let lines: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let pick = lines.iter().rev().find(|l| l.contains("Error") || l.contains("error:") || l.starts_with("FAIL") || l.contains("not found") || l.contains("No module")).or(lines.last());
    match pick {
        Some(l) => format!("the hidden tests failed: {}", l.chars().take(200).collect::<String>()),
        None => "the hidden tests failed with no output".into(),
    }
}

/// The Python command the built-in tasks are checked with.
pub fn py() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

fn read_dir_files(root: &Path) -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else if let (Ok(rel), Ok(text)) = (p.strip_prefix(root), std::fs::read_to_string(&p)) {
                out.push((rel.to_string_lossy().replace('\\', "/"), text));
            }
        }
    }
    let mut out = vec![];
    walk(root, root, &mut out);
    out.sort();
    out
}

/// Load a suite folder, or the built-in one.
pub fn suite(dir: Option<&Path>) -> Result<Vec<Task>> {
    let Some(dir) = dir else { return Ok(builtin()) };
    let mut tasks = vec![];
    let mut subs: Vec<PathBuf> = std::fs::read_dir(dir)?.flatten().map(|e| e.path()).filter(|p| p.join("task.md").is_file()).collect();
    subs.sort();
    for p in subs {
        tasks.push(Task {
            name: p.file_name().unwrap_or_default().to_string_lossy().into(),
            task: std::fs::read_to_string(p.join("task.md"))?.trim().into(),
            check: std::fs::read_to_string(p.join("check.txt")).map(|c| c.trim().to_string()).unwrap_or_else(|_| format!("{} -m unittest", py())),
            files: read_dir_files(&p.join("files")),
            hidden: read_dir_files(&p.join("hidden")),
        });
    }
    if tasks.is_empty() {
        bail!("{} has no tasks. Each task is a folder with a task.md.", dir.display());
    }
    Ok(tasks)
}

fn shell_quote(s: &str) -> String {
    // Both bash and PowerShell treat single quotes literally; PowerShell
    // doubles them, bash closes and reopens.
    if crate::proc::shell("")[0].to_lowercase().contains("powershell") {
        format!("'{}'", s.replace('\'', "''"))
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn write_files(dir: &Path, files: &[(String, String)]) -> Result<()> {
    for (name, text) in files {
        let p = dir.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(p, text)?;
    }
    Ok(())
}

async fn git(dir: &Path, args: &[&str]) -> crate::proc::Output {
    let mut v = vec!["git", "-c", "user.name=ocadox", "-c", "user.email=ocadox@localhost", "-c", "commit.gpgsign=false"];
    v.extend_from_slice(args);
    crate::proc::run_str(&v, Some(&dir.to_string_lossy()), 60).await
}

/// The task as every agent sees it: same words, and how to check their work.
fn prompt(t: &Task) -> String {
    format!("{}\n\nWhen you're done, this must pass: {}", t.task, t.check)
}

async fn run_ocadox(engine: &Arc<Engine>, dir: &Path, t: &Task, minutes: u64, pins: BTreeMap<String, String>) -> Result<Value> {
    // A copy of your setup pointed at the task's folder, with your measured scores.
    let mut cfg = engine.cfg.read().unwrap().clone();
    let mine = cfg.state_dir().join("scores.json");
    cfg.workspace = dir.to_string_lossy().into();
    cfg.path = None;
    if mine.is_file() {
        let _ = std::fs::copy(&mine, cfg.state_dir().join("scores.json"));
    }
    let e = Engine::new(cfg, engine.demo);
    e.start();
    e.refresh_availability().await;
    let run = e.start_run_opts(&prompt(t), RunOpts { replay: true, checks: Some(vec![t.check.clone()]), pins, ..Default::default() })?;
    let deadline = Instant::now() + Duration::from_secs(minutes * 60);
    while run.receipt.lock().unwrap().is_none() || run.active() {
        if Instant::now() > deadline {
            run.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let receipt = run.receipt.lock().unwrap().clone().unwrap_or(json!({}));
    // Whatever it produced, check it the same way as everyone else's.
    let (merged, merge_msg) = run.sandbox.merge().await;
    run.sandbox.discard().await;
    Ok(json!({"state": run.state(), "merged": merged, "merge_message": merge_msg, "fix_rounds": run.attempt.load(std::sync::atomic::Ordering::SeqCst), "error": *run.error.lock().unwrap(), "tokens": receipt["tokens_in"].as_u64().unwrap_or(0) + receipt["tokens_out"].as_u64().unwrap_or(0)}))
}

async fn run_external(command: &str, dir: &Path, t: &Task, minutes: u64) -> Value {
    let task_file = dir.join(".ocadox-task.md");
    let _ = std::fs::write(&task_file, prompt(t));
    let cmd = command.replace("{task}", &shell_quote(&prompt(t))).replace("{dir}", &shell_quote(&dir.to_string_lossy())).replace("{task_file}", &shell_quote(&task_file.to_string_lossy()));
    let r = crate::proc::run(&crate::proc::shell(&cmd), Some(&dir.to_string_lossy()), Duration::from_secs(minutes * 60)).await;
    let _ = std::fs::remove_file(&task_file);
    let tail: String = r.err.lines().chain(r.out.lines()).rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    json!({"exit": r.code, "timed_out": r.timed_out, "tail": tail})
}

/// One agent on one task, in a fresh folder. Returns the result row.
pub async fn one(engine: &Arc<Engine>, a: &Agent, t: &Task, minutes: u64) -> Value {
    one_with(engine, a, t, minutes, BTreeMap::new()).await
}

/// Ocadox on one task with models pinned to kinds of work (for `ocadox bench mine`).
pub async fn one_pinned(engine: &Arc<Engine>, t: &Task, pins: BTreeMap<String, String>, minutes: u64) -> Value {
    one_with(engine, &Agent { name: "ocadox".into(), command: None }, t, minutes, pins).await
}

async fn one_with(engine: &Arc<Engine>, a: &Agent, t: &Task, minutes: u64, pins: BTreeMap<String, String>) -> Value {
    let dir = std::env::temp_dir().join(format!("ocadox-compare-{}-{}-{:08x}", a.name, t.name, rand::random::<u32>()));
    let started = Instant::now();
    let setup = async {
        std::fs::create_dir_all(&dir)?;
        write_files(&dir, &t.files)?;
        git(&dir, &["init", "-q"]).await;
        git(&dir, &["add", "-A"]).await;
        git(&dir, &["commit", "-qm", "start", "--allow-empty"]).await;
        anyhow::Ok(())
    };
    if let Err(e) = setup.await {
        return json!({"agent": a.name, "task": t.name, "pass": false, "error": e.to_string()});
    }
    let agent_info = match &a.command {
        None => run_ocadox(engine, &dir, t, minutes, pins).await.unwrap_or_else(|e| json!({"error": e.to_string()})),
        Some(c) => run_external(c, &dir, t, minutes).await,
    };
    let seconds = started.elapsed().as_secs_f64();
    // Hidden tests go in only now, then the same check for everyone.
    let _ = write_files(&dir, &t.hidden);
    let check = crate::proc::run(&crate::proc::shell(&t.check), Some(&dir.to_string_lossy()), Duration::from_secs(300)).await;
    let changed = git(&dir, &["status", "--porcelain"]).await.out.lines().filter(|l| !l.ends_with(".ocadox/") && !l.contains(".ocadox/")).count();
    let out = check.err.lines().chain(check.out.lines()).rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    let _ = std::fs::remove_dir_all(&dir);
    json!({
        "agent": a.name, "task": t.name, "pass": check.code == 0 && !check.timed_out,
        "seconds": seconds.round() as u64, "files_changed": changed, "agent_info": agent_info, "check_output": out,
    })
}

/// Every agent on every task. `progress` sees each result as it lands.
pub async fn compare(engine: &Arc<Engine>, agents: &[Agent], tasks: &[Task], minutes: u64, progress: impl Fn(&Value)) -> Result<Value> {
    let mut results = vec![];
    for t in tasks {
        for a in agents {
            let r = one(engine, a, t, minutes).await;
            progress(&r);
            results.push(r);
        }
    }
    let mut totals = BTreeMap::new();
    for a in agents {
        let mine: Vec<&Value> = results.iter().filter(|r| r["agent"] == a.name.as_str()).collect();
        let passed = mine.iter().filter(|r| r["pass"] == true).count();
        let secs: f64 = mine.iter().filter_map(|r| r["seconds"].as_f64()).sum();
        totals.insert(a.name.clone(), json!({"passed": passed, "of": mine.len(), "seconds": secs.round() as u64}));
    }
    let hw = engine.monitor.last();
    let report = json!({
        "at": crate::now_secs(), "tasks": tasks.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
        "agents": agents.iter().map(|a| a.name.clone()).collect::<Vec<_>>(), "totals": totals, "results": results,
        "gpu": hw["gpu"]["name"], "vram_gb": hw["gpu"]["vram_total_gb"],
        "lineup": engine.cfg.read().unwrap().models.iter().map(|m| m.model.clone()).collect::<Vec<_>>(),
    });
    let dir = engine.cfg.read().unwrap().state_dir().join("compare");
    std::fs::create_dir_all(&dir)?;
    let stamp = crate::now_secs() as u64;
    std::fs::write(dir.join(format!("{stamp}.json")), serde_json::to_string_pretty(&report)?)?;
    std::fs::write(dir.join(format!("{stamp}.md")), markdown(&report))?;
    Ok(report)
}

/// The table to paste into a README or a post.
pub fn markdown(r: &Value) -> String {
    let agents: Vec<String> = r["agents"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(String::from)).collect();
    let mut s = format!("Head to head on {} ({} GB), {} tasks, unattended, hidden tests.\n\n| Task | {} |\n|---|{}\n", r["gpu"].as_str().unwrap_or("this machine"), r["vram_gb"].as_f64().unwrap_or(0.0).round(), r["tasks"].as_array().map(|a| a.len()).unwrap_or(0), agents.join(" | "), "---|".repeat(agents.len()));
    for t in r["tasks"].as_array().into_iter().flatten().filter_map(|t| t.as_str()) {
        let cells: Vec<String> = agents
            .iter()
            .map(|a| {
                r["results"].as_array().into_iter().flatten().find(|x| x["agent"] == a.as_str() && x["task"] == t).map(|x| format!("{} {}s", if x["pass"] == true { "pass" } else { "fail" }, x["seconds"])).unwrap_or_default()
            })
            .collect();
        s += &format!("| {t} | {} |\n", cells.join(" | "));
    }
    let tot: Vec<String> = agents.iter().map(|a| format!("**{}/{}** in {}s", r["totals"][a]["passed"], r["totals"][a]["of"], r["totals"][a]["seconds"])).collect();
    s += &format!("| **Total** | {} |\n", tot.join(" | "));
    if let Some(l) = r["lineup"].as_array().filter(|l| !l.is_empty()) {
        s += &format!("\nLobe's models: {}\n", l.iter().filter_map(|m| m.as_str()).collect::<Vec<_>>().join(", "));
    }
    s
}

fn f(name: &str, text: &str) -> (String, String) {
    (name.to_string(), text.to_string())
}

/// Five small Python tasks covering the usual kinds of work: write a function,
/// fix a bug, rename across files, parse a file, add a command-line flag.
pub fn builtin() -> Vec<Task> {
    let check = format!("{} -m unittest", py());
    vec![
        Task {
            name: "write-function".into(),
            task: "Implement slugify(text) in text_utils.py: lowercase, turn every run of characters that aren't letters or digits into a single hyphen, and strip hyphens from both ends.".into(),
            check: check.clone(),
            files: vec![
                f("text_utils.py", "def slugify(text):\n    raise NotImplementedError\n"),
                f("test_text_utils.py", "import unittest\nfrom text_utils import slugify\n\nclass T(unittest.TestCase):\n    def test_basic(self):\n        self.assertEqual(slugify('Hello World'), 'hello-world')\n"),
            ],
            hidden: vec![f("test_hidden_slugify.py", "import unittest\nfrom text_utils import slugify\n\nclass H(unittest.TestCase):\n    def test_edges(self):\n        self.assertEqual(slugify('  Hello, World!  '), 'hello-world')\n        self.assertEqual(slugify('a--b__c'), 'a-b-c')\n        self.assertEqual(slugify(''), '')\n        self.assertEqual(slugify('Version 2.0'), 'version-2-0')\n")],
        },
        Task {
            name: "fix-bug".into(),
            task: "page_count(total, per_page) in pages.py is wrong for some inputs. It should return how many pages are needed to show `total` items, `per_page` at a time. Fix it.".into(),
            check: check.clone(),
            files: vec![
                f("pages.py", "def page_count(total, per_page):\n    return total // per_page + 1\n"),
                f("test_pages.py", "import unittest\nfrom pages import page_count\n\nclass T(unittest.TestCase):\n    def test_partial(self):\n        self.assertEqual(page_count(11, 10), 2)\n"),
            ],
            hidden: vec![f("test_hidden_pages.py", "import unittest\nfrom pages import page_count\n\nclass H(unittest.TestCase):\n    def test_edges(self):\n        self.assertEqual(page_count(0, 10), 0)\n        self.assertEqual(page_count(10, 10), 1)\n        self.assertEqual(page_count(1, 10), 1)\n        self.assertEqual(page_count(21, 10), 3)\n")],
        },
        Task {
            name: "rename".into(),
            task: "Rename the function calc_total to order_total everywhere in the shop package. Don't leave the old name behind.".into(),
            check: check.clone(),
            files: vec![
                f("shop/__init__.py", ""),
                f("shop/orders.py", "def calc_total(items):\n    return sum(price * qty for price, qty in items)\n"),
                f("shop/cart.py", "from shop.orders import calc_total\n\n\ndef checkout(items, discount=0):\n    return round(calc_total(items) * (1 - discount), 2)\n"),
                f("test_cart.py", "import unittest\nfrom shop.cart import checkout\n\nclass T(unittest.TestCase):\n    def test_checkout(self):\n        self.assertEqual(checkout([(2.5, 2)]), 5.0)\n"),
            ],
            hidden: vec![f("test_hidden_rename.py", "import unittest\nimport shop.orders, shop.cart\n\nclass H(unittest.TestCase):\n    def test_renamed(self):\n        self.assertEqual(shop.orders.order_total([(1, 3)]), 3)\n        self.assertFalse(hasattr(shop.orders, 'calc_total'))\n        self.assertEqual(shop.cart.checkout([(10, 1)], 0.5), 5.0)\n")],
        },
        Task {
            name: "parse-file".into(),
            task: "Implement totals(path) in report.py. The file is a CSV with a header row `category,amount`. Return a dict from each category to the sum of its amounts as floats. Use the csv module so quoted values work.".into(),
            check: check.clone(),
            files: vec![
                f("report.py", "def totals(path):\n    raise NotImplementedError\n"),
                f("sample.csv", "category,amount\nfood,12.5\nrent,800\nfood,7.5\n"),
                f("test_report.py", "import unittest\nfrom report import totals\n\nclass T(unittest.TestCase):\n    def test_sample(self):\n        self.assertEqual(totals('sample.csv'), {'food': 20.0, 'rent': 800.0})\n"),
            ],
            hidden: vec![
                f("hidden.csv", "category,amount\n\"books, used\",3\n\"books, used\", 4.5\nfun,0\n"),
                f("test_hidden_report.py", "import unittest\nfrom report import totals\n\nclass H(unittest.TestCase):\n    def test_quoted(self):\n        self.assertEqual(totals('hidden.csv'), {'books, used': 7.5, 'fun': 0.0})\n"),
            ],
        },
        Task {
            name: "cli-flag".into(),
            task: "sortlines.py reads lines from a file named on the command line and prints them sorted. Add a --reverse flag that prints them in reverse order. Keep using argparse.".into(),
            check,
            files: vec![
                f("sortlines.py", "import argparse\n\n\ndef main(argv=None):\n    p = argparse.ArgumentParser()\n    p.add_argument('path')\n    a = p.parse_args(argv)\n    with open(a.path) as fh:\n        for line in sorted(fh.read().splitlines()):\n            print(line)\n\n\nif __name__ == '__main__':\n    main()\n"),
                f("test_sortlines.py", "import subprocess, sys, unittest, tempfile, os\n\nclass T(unittest.TestCase):\n    def test_sorted(self):\n        with tempfile.NamedTemporaryFile('w', delete=False, suffix='.txt') as f:\n            f.write('b\\na\\nc\\n')\n        out = subprocess.run([sys.executable, 'sortlines.py', f.name], capture_output=True, text=True).stdout\n        os.unlink(f.name)\n        self.assertEqual(out.split(), ['a', 'b', 'c'])\n"),
            ],
            hidden: vec![f("test_hidden_reverse.py", "import subprocess, sys, unittest, tempfile, os\n\nclass H(unittest.TestCase):\n    def test_reverse(self):\n        with tempfile.NamedTemporaryFile('w', delete=False, suffix='.txt') as f:\n            f.write('b\\na\\nc\\n')\n        out = subprocess.run([sys.executable, 'sortlines.py', '--reverse', f.name], capture_output=True, text=True).stdout\n        os.unlink(f.name)\n        self.assertEqual(out.split(), ['c', 'b', 'a'])\n")],
        },
    ]
}
