//! GitHub through the `gh` command-line tool, so Ocadox never holds a token.
//!
//!   issue → run        "Fix #42": the issue's title, body and comments become the task
//!   run → pull request squash the run into one commit under your git name,
//!                      push a branch, open the PR ("Closes #42" when it came from an issue)
//!   pull request → review  read the PR and its diff, answer as a review;
//!                      post it as a PR comment if you want
//!
//! Needs `gh` installed and signed in (`gh auth login`) and a GitHub remote.

use crate::engine::{Engine, RunOpts};
use crate::proc;
use crate::run::Run;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::sync::Arc;

const MAX_TASK: usize = 8000;
const MAX_DIFF: usize = 24_000;

fn ws(engine: &Engine) -> String {
    engine.cfg.read().unwrap().workspace.clone()
}

async fn gh(engine: &Engine, args: &[&str]) -> Result<String> {
    if engine.cfg.read().unwrap().offline {
        bail!("Offline mode is on, so GitHub is off. Turn it off in Limits to use GitHub.");
    }
    crate::net::record("https://github.com", "GitHub (gh)");
    if proc::which("gh").is_none() {
        bail!("The GitHub CLI (gh) isn't installed. Get it from https://cli.github.com, then run `gh auth login`.");
    }
    let mut v = vec!["gh"];
    v.extend_from_slice(args);
    let r = proc::run_str(&v, Some(&ws(engine)), 120).await;
    if r.code != 0 {
        let err = if r.err.trim().is_empty() { r.out.trim().to_string() } else { r.err.trim().to_string() };
        if err.contains("auth login") || err.contains("not logged") {
            bail!("gh isn't signed in. Run `gh auth login`, then try again.");
        }
        bail!("gh {} failed: {}", args.first().unwrap_or(&""), err.lines().last().unwrap_or(&err));
    }
    Ok(r.out)
}

async fn git(engine: &Engine, cwd: Option<&str>, args: &[&str]) -> proc::Output {
    let mut v = vec!["git"];
    v.extend_from_slice(args);
    let dir = cwd.map(String::from).unwrap_or_else(|| ws(engine));
    proc::run_str(&v, Some(&dir), 120).await
}

fn clip(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut cut = n;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n…(cut)", &s[..cut])
}

/// Is gh usable here? For the app to show or hide GitHub actions.
pub async fn status(engine: &Engine) -> Value {
    if engine.cfg.read().unwrap().offline {
        return json!({"ok": false, "why": "Offline mode is on."});
    }
    if proc::which("gh").is_none() {
        return json!({"ok": false, "why": "The GitHub CLI (gh) isn't installed."});
    }
    let remote = git(engine, None, &["remote", "get-url", "origin"]).await;
    if remote.code != 0 || !remote.out.contains("github") {
        return json!({"ok": false, "why": "This project has no GitHub remote named origin."});
    }
    let auth = proc::run_str(&["gh", "auth", "status"], Some(&ws(engine)), 20).await;
    if auth.code != 0 {
        return json!({"ok": false, "why": "gh isn't signed in. Run `gh auth login`."});
    }
    json!({"ok": true, "remote": remote.out.trim()})
}

/// Start a run from an issue number or URL.
pub async fn from_issue(engine: &Arc<Engine>, reference: &str, opts: RunOpts) -> Result<Arc<Run>> {
    let r = reference.trim().trim_start_matches('#');
    if r.is_empty() {
        bail!("Give an issue number or link.");
    }
    let out = gh(engine, &["issue", "view", r, "--json", "number,title,body,url,comments,labels"]).await?;
    let j: Value = serde_json::from_str(&out).map_err(|_| anyhow!("gh returned something unexpected for issue {r}."))?;
    let n = j["number"].as_u64().unwrap_or(0);
    let mut task = format!("Resolve GitHub issue #{n}: {}\n\n{}", j["title"].as_str().unwrap_or(""), j["body"].as_str().unwrap_or("").trim());
    let comments: Vec<String> = j["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some(format!("- {}: {}", c["author"]["login"].as_str().unwrap_or("someone"), c["body"].as_str()?.trim())))
        .collect();
    if !comments.is_empty() {
        task.push_str(&format!("\n\nDiscussion on the issue:\n{}", comments.join("\n")));
    }
    let task = clip(&task, MAX_TASK);
    let opts = RunOpts { source: Some(format!("issue #{n}")), ..opts };
    engine.start_run_opts(&task, opts)
}

fn issue_of(run: &Run) -> Option<u64> {
    run.source.as_deref()?.strip_prefix("issue #")?.parse().ok()
}

/// Squash a finished run into one commit on its own branch, push it, open a PR.
pub async fn open_pr(engine: &Arc<Engine>, run: &Arc<Run>) -> Result<Value> {
    if run.active() {
        bail!("The run is still going. Open a pull request when it's done.");
    }
    if run.mode == "ask" {
        bail!("A question has no changes to put in a pull request.");
    }
    let (Some(branch), Some(base)) = (run.sandbox.branch(), run.sandbox.base()) else {
        bail!("This run edited your files in place, so there's no branch to open a pull request from.");
    };
    run.sandbox.checkpoint("ocadox: final changes").await;
    let pr_branch = format!("ocadox/pr-{}", run.id);
    let tmp = std::env::temp_dir().join(format!("ocadox-pr-{}", run.id)).to_string_lossy().into_owned();
    let _ = std::fs::remove_dir_all(&tmp);
    let wt = git(engine, None, &["worktree", "add", "-q", "-b", &pr_branch, &tmp, &base]).await;
    if wt.code != 0 {
        bail!("Couldn't prepare the pull request branch: {}", wt.err.trim());
    }
    let cleanup = || async {
        git(engine, None, &["worktree", "remove", "--force", &tmp]).await;
    };
    let sq = git(engine, Some(&tmp), &["merge", "--squash", &branch]).await;
    if sq.code != 0 {
        cleanup().await;
        bail!("Couldn't combine the run's commits: {}", sq.err.trim());
    }
    let task = run.task.split("\n\n(This follows up").next().unwrap_or(&run.task).to_string();
    let staged = git(engine, Some(&tmp), &["diff", "--cached"]).await.out;
    let (title, summary) = engine.write_up(&task, &staged).await;
    let steps: Vec<String> = run
        .board
        .lock()
        .unwrap()
        .steps
        .iter()
        .filter(|s| s.status == "done")
        .map(|s| format!("- {} ({}): {}", s.goal, s.model.as_deref().unwrap_or("?"), s.summary.as_deref().unwrap_or("").lines().next().unwrap_or("")))
        .collect();
    let mut body = String::new();
    if !summary.is_empty() {
        body.push_str(&format!("{summary}\n\n"));
    }
    body.push_str(&format!("Made with [Ocadox](https://github.com/kennethyork/Ocadox) on local models.\n\n**Steps**\n{}\n", steps.join("\n")));
    if let Some(r) = run.receipt.lock().unwrap().clone() {
        let toks = r["tokens_in"].as_u64().unwrap_or(0) + r["tokens_out"].as_u64().unwrap_or(0);
        body.push_str(&format!("\n{} tokens in {}s on your own GPU.\n", toks, r["seconds"]));
    }
    if let Some(n) = issue_of(run) {
        body.push_str(&format!("\nCloses #{n}\n"));
    }
    // Your git identity if you have one set, else Ocadox's.
    let mut c = git(engine, Some(&tmp), &["commit", "-q", "-m", &title, "-m", &body]).await;
    if c.code != 0 && (c.err.contains("tell me who you are") || c.err.contains("user.email")) {
        c = git(engine, Some(&tmp), &["-c", "user.name=Ocadox", "-c", "user.email=ocadox@localhost", "commit", "-q", "-m", &title, "-m", &body]).await;
    }
    if c.code != 0 {
        cleanup().await;
        bail!("Couldn't commit: {}", if c.err.trim().is_empty() { c.out.trim() } else { c.err.trim() });
    }
    let push = git(engine, Some(&tmp), &["push", "-q", "-u", "origin", &pr_branch]).await;
    cleanup().await;
    if push.code != 0 {
        bail!("Couldn't push the branch: {}", push.err.trim());
    }
    let url = gh(engine, &["pr", "create", "--head", &pr_branch, "--title", &title, "--body", &body]).await?;
    let url = url.lines().rev().find(|l| l.starts_with("http")).unwrap_or(url.trim()).to_string();
    engine.bus.emit(json!({"type": "pr", "runId": run.id, "url": url}));
    Ok(json!({"url": url, "branch": pr_branch}))
}

/// Review a pull request as a question (nothing changes in your project).
pub async fn review_pr(engine: &Arc<Engine>, number: &str) -> Result<Arc<Run>> {
    let n = number.trim().trim_start_matches('#');
    let meta: Value = serde_json::from_str(&gh(engine, &["pr", "view", n, "--json", "number,title,body,url,baseRefName,headRefName"]).await?).map_err(|_| anyhow!("gh returned something unexpected for PR {n}."))?;
    let diff = gh(engine, &["pr", "diff", n]).await?;
    let num = meta["number"].as_u64().unwrap_or(0);
    let task = format!(
        "Review GitHub pull request #{num}: {}\n\nIts description:\n{}\n\nIts changes ({} into {}):\n```diff\n{}\n```\n\nRead any project files you need for context. Point out bugs, risky changes, missing tests and anything that doesn't fit the project's conventions, most serious first, with file and line. Say clearly whether it's ready to merge. Write the answer as a review comment for the author.",
        meta["title"].as_str().unwrap_or(""),
        clip(meta["body"].as_str().unwrap_or("(none)").trim(), 3000),
        meta["headRefName"].as_str().unwrap_or("?"),
        meta["baseRefName"].as_str().unwrap_or("?"),
        clip(&diff, MAX_DIFF)
    );
    let opts = RunOpts { mode: Some("ask".into()), source: Some(format!("pr #{num}")), ..Default::default() };
    engine.start_run_opts(&task, opts)
}

/// Post a finished review run's answer as a PR review comment.
pub async fn post_review(engine: &Arc<Engine>, run: &Arc<Run>) -> Result<Value> {
    let n = run.source.as_deref().and_then(|s| s.strip_prefix("pr #")).ok_or_else(|| anyhow!("That run wasn't a pull request review."))?.to_string();
    let answer = run.answer.lock().unwrap().clone().ok_or_else(|| anyhow!("The review isn't finished yet."))?;
    let body = format!("{answer}\n\n_Review by [Ocadox](https://github.com/kennethyork/Ocadox) on local models._");
    gh(engine, &["pr", "review", &n, "--comment", "--body", &body]).await?;
    Ok(json!({"ok": true, "pr": n}))
}
