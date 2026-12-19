//! Where a run's work happens, and how its commands are allowed to run.
//!
//!  - Each run gets its own git worktree on an `ocadox/run-<id>` branch, so your
//!    checked-out branch is never touched until you merge.
//!  - Every finished step is a checkpoint commit, so any step can be undone.
//!  - Commands go through the approval policy (ask / allowlist / auto), then
//!    run inside bubblewrap or Docker with the network off, under the
//!    governor's CPU and memory caps.

use crate::config::SandboxSpec;
use crate::engine::SharedCfg;
use crate::events::Bus;
use crate::hw::Governor;
use crate::proc::{self, Output};
use crate::wait_until;
use anyhow::{bail, Result};
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Pending {
    pub run: String,
    pub command: String,
    pub decided: Option<bool>,
}

/// Command approvals, shared by all runs.
pub struct Approvals {
    pub pending: Mutex<HashMap<String, Pending>>,
    pub session_allow: Mutex<Vec<String>>,
    bus: Bus,
}

impl Approvals {
    pub fn new(bus: Bus) -> Self {
        Self { pending: Mutex::new(HashMap::new()), session_allow: Mutex::new(vec![]), bus }
    }

    /// Answer a request from the UI or CLI. `always` allows that program for the rest of the session.
    pub fn answer(&self, id: &str, allow: bool, always: bool) {
        let mut p = self.pending.lock().unwrap();
        let Some(req) = p.get_mut(id) else { return };
        if allow && always {
            if let Some(first) = req.command.split_whitespace().next() {
                self.session_allow.lock().unwrap().push(first.to_string());
            }
        }
        req.decided = Some(allow);
        drop(p);
        self.bus.emit(json!({"type": "approval-done", "id": id, "allowed": allow}));
    }

    async fn request(&self, run: &str, command: &str) -> bool {
        let id = format!("{:08x}", rand::random::<u32>());
        self.pending.lock().unwrap().insert(id.clone(), Pending { run: run.into(), command: command.into(), decided: None });
        self.bus.emit(json!({"type": "approval", "id": id, "runId": run, "command": command}));
        wait_until(|| self.pending.lock().unwrap().get(&id).map(|p| p.decided.is_some()).unwrap_or(true)).await;
        self.pending.lock().unwrap().remove(&id).and_then(|p| p.decided).unwrap_or(false)
    }

    pub fn deny_all_for(&self, run: &str) {
        let ids: Vec<String> = self.pending.lock().unwrap().iter().filter(|(_, p)| p.run == run).map(|(k, _)| k.clone()).collect();
        for id in ids {
            self.answer(&id, false, false);
        }
    }
}

#[derive(Debug, Clone, Default)]
struct State {
    root: String,
    branch: Option<String>,
    base: Option<String>,
    worktree: bool,
}

pub struct Sandbox {
    /// Commits taken back by undo, newest last, for redo.
    redo: Mutex<Vec<String>>,
    cfg: SharedCfg,
    gov: Arc<Governor>,
    approvals: Arc<Approvals>,
    bus: Bus,
    pub run_id: String,
    /// Start from this commit instead of HEAD (benchmark replays).
    pub start_at: Option<String>,
    /// Nobody is watching (benchmarks, night shift): commands that would need
    /// approval are refused instead of waiting.
    pub unattended: bool,
    /// Commands refused because nobody is asked (quiet or unattended runs),
    /// listed at the end so you can run any of them yourself.
    /// Shared with Best-of-N attempts' sandboxes, so their skips are listed too.
    pub refused: Arc<Mutex<Vec<String>>>,
    /// Diff and merge against this commit instead of the starting one
    /// (a follow-up continues another run's branch but shows all changes).
    pub keep_base: Option<String>,
    /// This run's own check commands, which its agents may run without asking.
    pub checks: Vec<String>,
    state: Mutex<State>,
}

impl Sandbox {
    pub fn new(cfg: SharedCfg, gov: Arc<Governor>, approvals: Arc<Approvals>, bus: Bus, run_id: String) -> Self {
        let root = cfg.read().unwrap().workspace.clone();
        Self { redo: Default::default(), cfg, gov, approvals, bus, run_id, start_at: None, unattended: false, refused: Default::default(), keep_base: None, checks: vec![], state: Mutex::new(State { root, ..Default::default() }) }
    }

    pub fn root(&self) -> String {
        self.state.lock().unwrap().root.clone()
    }
    pub fn branch(&self) -> Option<String> {
        self.state.lock().unwrap().branch.clone()
    }
    pub fn is_worktree(&self) -> bool {
        self.state.lock().unwrap().worktree
    }
    /// The run branch's current commit.
    pub async fn head(&self) -> Option<String> {
        let st = self.state.lock().unwrap().clone();
        if !st.worktree {
            return None;
        }
        let r = git(&["rev-parse", "HEAD"], &st.root).await;
        (r.code == 0).then(|| r.out.trim().to_string())
    }

    /// Put the run's folder back exactly as it was at `rev` (one of its own
    /// commits): later commits and unsaved changes go. Ignored files (build
    /// output) stay. False outside a worktree, where nothing is touched.
    pub async fn reset_to(&self, rev: &str) -> bool {
        let st = self.state.lock().unwrap().clone();
        if !st.worktree || rev.trim().is_empty() {
            return false;
        }
        let ok = git(&["reset", "-q", "--hard", rev], &st.root).await.code == 0;
        if ok {
            git(&["clean", "-q", "-fd"], &st.root).await;
            self.redo.lock().unwrap().clear();
        }
        ok
    }

    /// What changed since `rev`, committed or not.
    pub async fn diff_since(&self, rev: &str) -> String {
        let st = self.state.lock().unwrap().clone();
        if !st.worktree {
            return String::new();
        }
        git(&["add", "-A"], &st.root).await;
        git(&["diff", "--cached", rev], &st.root).await.out
    }

    /// Where the run lives, for saving it.
    pub fn snapshot(&self) -> serde_json::Value {
        let st = self.state.lock().unwrap().clone();
        serde_json::json!({"root": st.root, "branch": st.branch, "base": st.base, "worktree": st.worktree})
    }

    /// Put a saved run back where it was.
    pub fn restore(&mut self, root: &str, branch: Option<String>, base: Option<String>, worktree: bool) {
        let root = if worktree { root.to_string() } else { self.workspace() };
        *self.state.lock().unwrap() = State { root, branch, base, worktree };
    }

    pub fn base(&self) -> Option<String> {
        self.state.lock().unwrap().base.clone()
    }

    fn workspace(&self) -> String {
        self.cfg.read().unwrap().workspace.clone()
    }

    fn note(&self, text: &str) {
        self.bus.emit(json!({"type": "note", "runId": self.run_id, "text": text}));
    }

    pub async fn prepare(&self) -> Result<()> {
        let ws = self.workspace();
        let (enabled, state_dir) = {
            let c = self.cfg.read().unwrap();
            (c.sandbox.worktrees, c.state_dir())
        };
        if !is_git_repo(&ws).await {
            self.note("This folder isn't a git repository, so the run edits files in place and steps can't be undone. Run \"git init\" and commit to get worktrees and checkpoints.");
            return Ok(());
        }
        if !enabled {
            return Ok(());
        }
        let rev = self.start_at.clone().unwrap_or_else(|| "HEAD".into());
        let head = git(&["rev-parse", &rev], &ws).await;
        if head.code != 0 {
            self.note("The repository has no commits yet, so the run edits files in place. Make a first commit to get worktrees.");
            return Ok(());
        }
        self.ensure_excluded(&ws).await;
        let base = head.out.trim().to_string();
        let branch = format!("ocadox/run-{}", self.run_id);
        let dir = state_dir.join("worktrees").join(&self.run_id).to_string_lossy().into_owned();
        let r = git(&["worktree", "add", "-q", "-b", &branch, &dir, &base], &ws).await;
        if r.code != 0 {
            bail!("Could not create a worktree: {}", r.err.trim());
        }
        let base = self.keep_base.clone().unwrap_or(base);
        *self.state.lock().unwrap() = State { root: dir, branch: Some(branch), base: Some(base), worktree: true };
        if !git(&["status", "--porcelain"], &ws).await.out.trim().is_empty() {
            self.note("You have uncommitted changes. The run starts from your last commit and won't see them.");
        }
        Ok(())
    }

    /// A throwaway worktree branched from this one's current HEAD, for one
    /// tournament contestant.
    pub async fn child(&self, label: &str) -> Result<Sandbox> {
        let st = self.state.lock().unwrap().clone();
        if !st.worktree {
            bail!("Tournaments need the run to have its own git worktree.");
        }
        let head = git(&["rev-parse", "HEAD"], &st.root).await.out.trim().to_string();
        let branch = format!("ocadox/run-{}-{label}", self.run_id);
        let dir = self.cfg.read().unwrap().state_dir().join("worktrees").join(format!("{}-{label}", self.run_id)).to_string_lossy().into_owned();
        let r = git(&["worktree", "add", "-q", "-b", &branch, &dir, &head], &st.root).await;
        if r.code != 0 {
            bail!("Could not create a contestant worktree: {}", r.err.trim());
        }
        Ok(Sandbox {
            redo: Default::default(),
            cfg: self.cfg.clone(),
            gov: self.gov.clone(),
            approvals: self.approvals.clone(),
            bus: self.bus.clone(),
            run_id: self.run_id.clone(),
            start_at: None,
            unattended: self.unattended,
            refused: self.refused.clone(),
            keep_base: None,
            checks: vec![],
            state: Mutex::new(State { root: dir, branch: Some(branch), base: Some(head), worktree: true }),
        })
    }

    /// Apply a patch (from a step that ran in parallel) to this worktree.
    pub async fn apply_patch(&self, patch: &str) -> Result<()> {
        if patch.trim().is_empty() {
            return Ok(());
        }
        let tmp = std::env::temp_dir().join(format!("ocadox-par-{:08x}.patch", rand::random::<u32>()));
        std::fs::write(&tmp, patch)?;
        let t = tmp.to_string_lossy().to_string();
        let root = self.root();
        let mut r = git(&["apply", "--3way", &t], &root).await;
        if r.code != 0 {
            r = git(&["apply", &t], &root).await;
        }
        let _ = std::fs::remove_file(&tmp);
        if r.code != 0 {
            bail!("{}", if r.err.trim().is_empty() { r.out.trim().to_string() } else { r.err.trim().to_string() });
        }
        Ok(())
    }

    /// Bring a contestant's commits into this worktree (fast-forward).
    pub async fn take(&self, child: &Sandbox) -> Result<()> {
        let branch = child.branch().unwrap_or_default();
        let r = git(&["merge", "--ff-only", "-q", &branch], &self.root()).await;
        if r.code != 0 {
            bail!("Couldn't apply the winning attempt: {}", r.err.trim());
        }
        Ok(())
    }

    /// Lines changed since this worktree's base, as (added, removed).
    pub async fn churn(&self) -> (u64, u64) {
        let st = self.state.lock().unwrap().clone();
        let out = git(&["diff", "--numstat", st.base.as_deref().unwrap_or("HEAD")], &st.root).await.out;
        out.lines().fold((0, 0), |(a, d), l| {
            let mut it = l.split_whitespace();
            (a + it.next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0), d + it.next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0))
        })
    }

    /// Commit whatever the step changed. Returns the short hash, or None if nothing changed.
    pub async fn checkpoint(&self, message: &str) -> Option<String> {
        if !self.is_worktree() {
            return None;
        }
        let root = self.root();
        git(&["add", "-A"], &root).await;
        if git(&["status", "--porcelain"], &root).await.out.trim().is_empty() {
            return None;
        }
        git(&["-c", "user.name=Ocadox", "-c", "user.email=ocadox@localhost", "commit", "-q", "-m", message], &root).await;
        // New work: what was undone can't come back on top of it.
        self.redo.lock().unwrap().clear();
        Some(git(&["rev-parse", "--short", "HEAD"], &root).await.out.trim().to_string())
    }

    pub async fn diff(&self) -> String {
        let st = self.state.lock().unwrap().clone();
        if !st.worktree {
            return git(&["diff"], &st.root).await.out;
        }
        git(&["add", "-A"], &st.root).await;
        git(&["diff", "--cached", st.base.as_deref().unwrap_or("HEAD")], &st.root).await.out
    }

    /// Throw away the most recent checkpoint.
    pub async fn undo(&self) -> bool {
        let st = self.state.lock().unwrap().clone();
        if !st.worktree {
            return false;
        }
        let head = git(&["rev-parse", "HEAD"], &st.root).await.out.trim().to_string();
        if Some(head) == st.base {
            return false;
        }
        let undone = head_of(&st.root).await;
        let ok = git(&["reset", "-q", "--hard", "HEAD~1"], &st.root).await.code == 0;
        if ok {
            self.redo.lock().unwrap().extend(undone);
        }
        ok
    }

    /// Bring back what the last undo took away (until new work is done).
    pub async fn redo(&self) -> bool {
        let st = self.state.lock().unwrap().clone();
        let Some(sha) = self.redo.lock().unwrap().last().cloned() else { return false };
        // Only straight back on top of where it came from.
        let parent = git(&["rev-parse", &format!("{sha}~1")], &st.root).await.out.trim().to_string();
        if head_of(&st.root).await.as_deref() != Some(parent.as_str()) {
            self.redo.lock().unwrap().clear();
            return false;
        }
        let ok = git(&["reset", "-q", "--hard", &sha], &st.root).await.code == 0;
        if ok {
            self.redo.lock().unwrap().pop();
        }
        ok
    }

    /// Bring the run's changes into your project as staged, uncommitted changes.
    pub async fn merge(&self) -> (bool, String) {
        if !self.is_worktree() {
            return (true, "The run already edited your files in place.".into());
        }
        self.checkpoint("ocadox: final changes").await;
        let branch = self.branch().unwrap_or_default();
        let r = git(&["merge", "--squash", &branch], &self.workspace()).await;
        if r.code == 0 {
            (true, "Merged. The changes are staged in your project for you to review and commit.".into())
        } else {
            (false, format!("Merge failed: {}", if r.err.trim().is_empty() { r.out.trim() } else { r.err.trim() }))
        }
    }

    /// Bring only the chosen hunks (path, index) into your project, staged.
    pub async fn merge_hunks(&self, chosen: &[(String, usize)]) -> (bool, String) {
        if !self.is_worktree() {
            return (false, "This run edited your files in place, so there's nothing to pick from.".into());
        }
        self.checkpoint("ocadox: final changes").await;
        let files = crate::patch::parse(&self.diff().await);
        let patch = crate::patch::select(&files, chosen);
        if patch.trim().is_empty() {
            return (false, "Pick at least one change to merge.".into());
        }
        let tmp = std::env::temp_dir().join(format!("ocadox-pick-{:08x}.patch", rand::random::<u32>()));
        if std::fs::write(&tmp, &patch).is_err() {
            return (false, "Couldn't write the patch to a temporary file.".into());
        }
        let ws = self.workspace();
        let t = tmp.to_string_lossy().to_string();
        let mut r = git(&["apply", "--3way", "--index", &t], &ws).await;
        if r.code != 0 {
            r = git(&["apply", "--index", &t], &ws).await;
        }
        let _ = std::fs::remove_file(&tmp);
        if r.code == 0 {
            let n = chosen.len();
            (true, format!("Merged {n} change{}. They're staged in your project for you to review and commit.", if n == 1 { "" } else { "s" }))
        } else {
            (false, format!("Those changes don't apply cleanly to your project: {}", if r.err.trim().is_empty() { r.out.trim() } else { r.err.trim() }))
        }
    }

    pub async fn discard(&self) {
        let st = self.state.lock().unwrap().clone();
        if !st.worktree {
            return;
        }
        let ws = self.workspace();
        git(&["worktree", "remove", "--force", &st.root], &ws).await;
        if let Some(b) = &st.branch {
            git(&["branch", "-D", b], &ws).await;
        }
        let mut s = self.state.lock().unwrap();
        s.worktree = false;
        s.root = ws;
    }

    /// Run a shell command for an agent, after approval. `denied` is true if you said no.
    pub async fn command(&self, command: &str, timeout_secs: u64, pre_approved: bool) -> (Output, bool) {
        self.command_in(command, "", timeout_secs, pre_approved).await
    }

    /// The same, starting in `subdir` of the run's folder (already checked to be inside it).
    pub async fn command_in(&self, command: &str, subdir: &str, timeout_secs: u64, pre_approved: bool) -> (Output, bool) {
        if !pre_approved && !self.approve(command).await {
            return (Output { code: 126, err: "You denied this command.".into(), ..Default::default() }, true);
        }
        let sb: SandboxSpec = self.cfg.read().unwrap().sandbox.clone();
        let base = self.root();
        let sub = subdir.trim_matches(['/', '\\']).to_string();
        let root = if sub.is_empty() || sub == "." { base.clone() } else { Path::new(&base).join(&sub).to_string_lossy().into_owned() };
        let s = |x: &str| x.to_string();
        let argv: Vec<String> = match sb.mode.as_str() {
            "bwrap" => {
                let mut v = vec![s("bwrap"), s("--ro-bind"), s("/"), s("/"), s("--dev"), s("/dev"), s("--proc"), s("/proc"), s("--tmpfs"), s("/tmp"), s("--bind"), base.clone(), base.clone(), s("--chdir"), root.clone()];
                if !sb.network || self.cfg.read().unwrap().offline {
                    v.push(s("--unshare-net"));
                }
                v.extend([s("--die-with-parent"), s("--"), s("bash"), s("-lc"), s(command)]);
                v
            }
            // macOS's built-in sandbox: the command can't write outside the
            // worktree and /tmp, and with the network off it can reach only this Mac.
            "seatbelt" => {
                let no_net = !sb.network || self.cfg.read().unwrap().offline;
                let git_dir = format!("{}/.git", self.cfg.read().unwrap().workspace);
                vec![s("sandbox-exec"), s("-p"), seatbelt_profile(&[base.as_str(), git_dir.as_str()], no_net), s("bash"), s("-lc"), s(command)]
            }
            "docker" => {
                let mut v = vec![s("docker"), s("run"), s("--rm"), s("-v"), format!("{base}:/work"), s("-w"), if sub.is_empty() || sub == "." { s("/work") } else { format!("/work/{}", sub.replace('\\', "/")) }];
                if !sb.network || self.cfg.read().unwrap().offline {
                    v.extend([s("--network"), s("none")]);
                }
                v.extend([sb.docker_image.clone(), s("bash"), s("-lc"), s(command)]);
                v
            }
            _ => proc::shell(command),
        };
        (proc::run(&self.gov.wrap(argv), Some(&root), Duration::from_secs(timeout_secs)).await, false)
    }

    async fn approve(&self, command: &str) -> bool {
        let sb = self.cfg.read().unwrap().sandbox.clone();
        if sb.approval == "auto" {
            return true;
        }
        let t = command.trim_start();
        let session = self.approvals.session_allow.lock().unwrap().clone();
        let mut prefixes: Vec<&String> = session.iter().collect();
        if sb.approval == "allowlist" {
            prefixes.extend(sb.allowlist.iter());
        }
        let has_shell_ops = t.contains([';', '&', '|', '`', '$', '<', '>']);
        if !has_shell_ops && prefixes.iter().any(|p| t == p.as_str() || t.starts_with(&format!("{p} "))) {
            return true;
        }
        // Your test commands and commands that only read, so agents can check their own work.
        let mut checks = self.checks.clone();
        checks.extend(self.cfg.read().unwrap().checker.commands.iter().cloned());
        if checks.iter().any(|c| c.trim() == t.trim()) || (!has_shell_ops && read_only(t)) {
            return true;
        }
        if self.unattended {
            self.bus.emit(json!({"type": "note", "runId": self.run_id, "text": format!("Skipped `{command}`: it needs approval, and this run doesn't ask. Add it to sandbox.allowlist to allow it.")}));
            self.refused.lock().unwrap().push(command.to_string());
            return false;
        }
        self.approvals.request(&self.run_id, command).await
    }

    async fn ensure_excluded(&self, ws: &str) {
        let git_dir = git(&["rev-parse", "--git-common-dir"], ws).await.out.trim().to_string();
        if git_dir.is_empty() {
            return;
        }
        let gd = if Path::new(&git_dir).is_absolute() { git_dir } else { format!("{ws}/{git_dir}") };
        let exclude = format!("{gd}/info/exclude");
        let line = format!("/{}/", self.cfg.read().unwrap().state_dir.trim_matches('/'));
        let cur = std::fs::read_to_string(&exclude).unwrap_or_default();
        if !cur.contains(&line) {
            let _ = std::fs::create_dir_all(format!("{gd}/info"));
            let _ = std::fs::write(&exclude, format!("{}\n{line}\n", cur.trim_end()));
        }
    }
}

/// Commands that only look: listing, reading, searching, and git's read-only
/// subcommands. No shell operators (checked by the caller), and none of
/// find's options that run or delete things.
pub fn read_only(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    let Some(first) = words.first() else { return false };
    let first = first.trim_end_matches(".exe");
    match first {
        "ls" | "dir" | "cat" | "head" | "tail" | "wc" | "grep" | "rg" | "pwd" | "tree" | "file" | "stat" | "which" | "du" => true,
        "find" => !words.iter().any(|w| matches!(*w, "-exec" | "-execdir" | "-delete" | "-ok" | "-okdir" | "-fprint" | "-fprintf" | "-fls")),
        "git" => {
            let sub = words.iter().skip(1).find(|w| !w.starts_with('-')).copied().unwrap_or("");
            matches!(sub, "status" | "diff" | "log" | "show" | "ls-files" | "grep" | "blame" | "rev-parse")
                || (sub == "branch" && words.len() == 2)
        }
        _ => false,
    }
}

async fn is_git_repo(dir: &str) -> bool {
    git(&["rev-parse", "--is-inside-work-tree"], dir).await.code == 0
}

async fn git(args: &[&str], cwd: &str) -> Output {
    let mut v = vec!["git"];
    v.extend_from_slice(args);
    proc::run_str(&v, Some(cwd), 60).await
}

/// A sandbox-exec profile: writes only in the worktree, temp folders and
/// caches; with `no_net`, network only to this machine.
pub fn seatbelt_profile(writable: &[&str], no_net: bool) -> String {
    let q = |p: &str| p.replace('\\', "\\\\").replace('"', "\\\"");
    let home = std::env::var("HOME").unwrap_or_default();
    let mut paths: Vec<String> = writable.iter().map(|p| q(p)).collect();
    paths.extend(["/private/tmp".into(), "/private/var/folders".into(), "/dev".into(), format!("{}/Library/Caches", q(&home)), format!("{}/.cache", q(&home))]);
    let mut p = String::from("(version 1)(allow default)(deny file-write*)(allow file-write*");
    for x in paths {
        p += &format!(" (subpath \"{x}\")");
    }
    p += ")";
    if no_net {
        p += "(deny network-outbound)(allow network-outbound (remote ip \"localhost:*\") (remote unix-socket))";
    }
    p
}

async fn head_of(root: &str) -> Option<String> {
    let r = git(&["rev-parse", "HEAD"], root).await;
    (r.code == 0).then(|| r.out.trim().to_string())
}

#[cfg(test)]
mod seatbelt_tests {
    #[test]
    fn profile_limits_writes_and_network() {
        let p = super::seatbelt_profile(&["/Users/k/proj \"x\""], true);
        assert!(p.starts_with("(version 1)(allow default)(deny file-write*)"));
        assert!(p.contains(r#"(subpath "/Users/k/proj \"x\"")"#));
        assert!(p.contains("(deny network-outbound)"));
        assert!(!super::seatbelt_profile(&["/a"], false).contains("network"));
    }
}
