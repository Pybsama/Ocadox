//! Your VPS (or any GPU server you rent), set up and run from Ocadox.
//!
//! Ocadox reaches it with the `ssh` program your system already has, using a
//! key of its own (~/.ocadox/ssh/id_ed25519) or yours. From here you can:
//!
//! - **set it up**: Ocadox sends scripts/gpu-node.sh and runs it, shows its
//!   progress (the Tailscale sign-in link too), reboots it once after the
//!   driver goes in and carries on, then adds it as a machine. Models run on
//!   it (Ollama, ollama37 on a K80, llama.cpp, vLLM), and with "Ocadox all the
//!   time" Ocadox itself does, so it keeps working with your PC off;
//! - **manage it**: its GPU, services, models and disk; pull or remove
//!   models; restart a service; update Ocadox there; read the logs;
//! - **push** a project and what your brain learned to its Ocadox, and **pull**
//!   them back. Projects go over git through SSH; no GitHub needed.
//!
//! SSH is only how Ocadox sets the server up and manages it. Your models are
//! only ever reached over Tailscale, never the server's public address.
//! The list of servers is per computer, in ~/.ocadox/vps.json.

use crate::engine::Engine;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The setup script, as shipped with this Ocadox.
pub const SCRIPT: &str = include_str!("../../../scripts/gpu-node.sh");

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Vps {
    pub id: String,
    pub host: String,
    pub user: String,
    pub port: u16,
    /// A key file of your own; empty: Ocadox's, then your usual ones.
    pub key: String,
    /// Filled in by setup.
    pub tailscale: String,
    pub node: String,
    pub token: String,
    /// Ocadox running there all the time (http://<tailscale>:7879), if set up.
    #[serde(alias = "lobe")]
    pub ocadox: String,
    pub workspace: String,
    pub k80: bool,
    pub servers: String,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

fn ocadox_home() -> PathBuf {
    std::env::var_os("OCADOX_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".ocadox"))
}

fn list_file() -> PathBuf {
    ocadox_home().join("vps.json")
}

pub fn list() -> Vec<Vps> {
    std::fs::read_to_string(list_file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save(all: &[Vps]) -> Result<()> {
    std::fs::create_dir_all(ocadox_home())?;
    std::fs::write(list_file(), serde_json::to_string_pretty(all)? + "\n")?;
    Ok(())
}

pub fn get(id: &str) -> Result<Vps> {
    list().into_iter().find(|v| v.id == id).ok_or_else(|| anyhow!("There's no server {id}. Add it first (Limits > Machines > Set up a VPS, or ocadox vps add)."))
}

fn update(v: &Vps) -> Result<()> {
    let mut all = list();
    all.retain(|x| x.id != v.id);
    all.push(v.clone());
    save(&all)
}

/// Add a server (by address and SSH login), or change one.
pub fn add(host: &str, user: &str, port: u16, key: &str, name: &str) -> Result<Vps> {
    let host = host.trim().trim_start_matches("ssh://").to_string();
    let (user, host) = match host.split_once('@') {
        Some((u, h)) => (u.to_string(), h.to_string()),
        None => (if user.trim().is_empty() { "root".to_string() } else { user.trim().to_string() }, host),
    };
    if host.is_empty() || host.contains(char::is_whitespace) || host.starts_with('-') {
        bail!("Give the server's address, like 203.0.113.5 or vps.example.com.");
    }
    if user.is_empty() || user.starts_with('-') || user.contains(char::is_whitespace) {
        bail!("Give the SSH user, like root.");
    }
    let id = slug(if name.trim().is_empty() { &host } else { name });
    let mut v = list().into_iter().find(|x| x.id == id).unwrap_or_default();
    v.id = id;
    v.host = host;
    v.user = user;
    v.port = if port == 0 { 22 } else { port };
    v.key = key.trim().to_string();
    update(&v)?;
    Ok(v)
}

pub fn remove(id: &str) -> Result<()> {
    let mut all = list();
    let before = all.len();
    all.retain(|x| x.id != id);
    if all.len() == before {
        bail!("There's no server {id}.");
    }
    save(&all)
}

fn slug(s: &str) -> String {
    let t: String = s.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let t = t.trim_matches('-').chars().take(30).collect::<String>();
    if t.is_empty() { "vps".into() } else { t }
}

/// Quote for a POSIX shell.
pub fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ------------------------------------------------------------------ SSH

fn ssh_dir() -> PathBuf {
    ocadox_home().join("ssh")
}

/// Ocadox's own SSH key: made the first time, the public half to add to the
/// server (most VPS panels have an "SSH keys" page).
pub async fn key() -> Result<Value> {
    let dir = ssh_dir();
    std::fs::create_dir_all(&dir)?;
    let k = dir.join("id_ed25519");
    if !k.is_file() {
        let keygen = crate::proc::which("ssh-keygen").ok_or_else(no_ssh)?;
        let host = crate::proc::run_str(&["hostname"], None, 5).await.out.trim().to_string();
        let r = crate::proc::run_str(&[&keygen, "-q", "-t", "ed25519", "-N", "", "-C", &format!("ocadox@{host}"), "-f", &k.to_string_lossy()], None, 30).await;
        if r.code != 0 {
            bail!("Couldn't make an SSH key: {}", r.err.trim());
        }
    }
    let public = std::fs::read_to_string(k.with_extension("pub")).unwrap_or_default().trim().to_string();
    Ok(json!({"path": k, "public": public}))
}

fn no_ssh() -> anyhow::Error {
    anyhow!("Ocadox needs the ssh program. On Windows: Settings > System > Optional features > OpenSSH Client. On Linux: install openssh-client.")
}

/// The ssh command line for a server (everything but the remote command).
fn ssh_args(v: &Vps) -> Result<Vec<String>> {
    let ssh = crate::proc::which("ssh").ok_or_else(no_ssh)?;
    std::fs::create_dir_all(ssh_dir())?;
    let mut a = vec![
        ssh,
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        format!("UserKnownHostsFile={}", ssh_dir().join("known_hosts").display()),
        "-o".into(),
        "ConnectTimeout=15".into(),
        "-o".into(),
        "ServerAliveInterval=20".into(),
        "-p".into(),
        v.port.max(1).to_string(),
    ];
    let own = ssh_dir().join("id_ed25519");
    if !v.key.is_empty() {
        a.extend(["-i".into(), v.key.clone()]);
    } else if own.is_file() {
        a.extend(["-i".into(), own.to_string_lossy().into_owned()]);
    }
    a.push(format!("{}@{}", v.user, v.host));
    Ok(a)
}

/// The same, as one string for GIT_SSH_COMMAND (without the user@host).
fn git_ssh_command(v: &Vps) -> Result<String> {
    let mut a = ssh_args(v)?;
    a.pop();
    Ok(a.iter().map(|x| if x.contains(char::is_whitespace) || x.contains('\\') { format!("\"{}\"", x.replace('"', "\\\"")) } else { x.clone() }).collect::<Vec<_>>().join(" "))
}

/// Run as root: the command itself for root, else through `sudo -n`.
fn as_root(v: &Vps, cmd: &str) -> String {
    if v.user == "root" {
        cmd.to_string()
    } else {
        format!("sudo -n sh -c {}", sq(cmd))
    }
}

pub struct Ran {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Ran {
    /// The last thing it said (for an error message), without colours.
    pub fn last(&self) -> String {
        let both = format!("{}\n{}", self.out, self.err);
        plain(both.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim())
    }
}

/// Run a command on the server; each line of output goes to `line` as it
/// comes. `input` is sent to its stdin.
pub async fn run(v: &Vps, cmd: &str, input: Option<&[u8]>, secs: u64, mut line: impl FnMut(&str) + Send) -> Result<Ran> {
    let a = ssh_args(v)?;
    let mut c = tokio::process::Command::new(&a[0]);
    crate::proc::no_window(&mut c);
    c.args(&a[1..]).arg(format!("{cmd} 2>&1")).stdin(if input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() }).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    let mut child = c.spawn().context("Couldn't start ssh")?;
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        let data = data.to_vec();
        tokio::spawn(async move {
            let _ = stdin.write_all(&data).await;
            let _ = stdin.shutdown().await;
        });
    }
    let mut out = String::new();
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("no output"))?;
    let stderr = child.stderr.take().ok_or_else(|| anyhow!("no output"))?;
    let err_task = tokio::spawn(async move {
        let mut s = String::new();
        let mut r = BufReader::new(stderr).lines();
        while let Ok(Some(l)) = r.next_line().await {
            s.push_str(&l);
            s.push('\n');
        }
        s
    });
    let read = async {
        let mut r = BufReader::new(stdout).lines();
        while let Ok(Some(l)) = r.next_line().await {
            line(&l);
            out.push_str(&l);
            out.push('\n');
        }
    };
    if tokio::time::timeout(Duration::from_secs(secs), read).await.is_err() {
        let _ = child.kill().await;
        bail!("The server didn't finish in {} minutes.", secs / 60);
    }
    let status = child.wait().await?;
    let err = err_task.await.unwrap_or_default();
    let code = status.code().unwrap_or(-1);
    // ssh itself failed (255): say why in plain words.
    if code == 255 && !err.trim().is_empty() {
        bail!("{}", ssh_trouble(v, &err));
    }
    Ok(Ran { code, out, err })
}

/// Run and collect the output.
pub async fn run_quiet(v: &Vps, cmd: &str, secs: u64) -> Result<Ran> {
    run(v, cmd, None, secs, |_| {}).await
}

fn ssh_trouble(v: &Vps, err: &str) -> String {
    let e = err.trim();
    if e.contains("Permission denied") {
        format!("The server turned down Ocadox's SSH key. Add Ocadox's public key (Set up a VPS shows it, or ocadox vps key) to {}'s ~/.ssh/authorized_keys on {} (your VPS panel's SSH keys page does this), then try again.", v.user, v.host)
    } else if e.contains("Could not resolve") || e.contains("Name or service not known") {
        format!("Couldn't find {}. Check the address.", v.host)
    } else if e.contains("timed out") || e.contains("Connection refused") || e.contains("No route") {
        format!("Couldn't reach {} on port {}. Check the address and that SSH is on.", v.host, v.port)
    } else if e.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        format!("{}'s SSH identity changed since Ocadox last connected (a reinstalled server?). If that's expected, remove its line from {}.", v.host, ssh_dir().join("known_hosts").display())
    } else {
        format!("SSH to {} failed: {}", v.host, e.lines().last().unwrap_or(e))
    }
}

/// Can Ocadox log in, and as root (or with sudo)? What is the server?
pub async fn check(v: &Vps) -> Result<Value> {
    let r = run_quiet(v, "id -u; (. /etc/os-release 2>/dev/null && echo \"$PRETTY_NAME\") || uname -s; (nvidia-smi -L 2>/dev/null || lspci 2>/dev/null | grep -i nvidia || echo none) | head -4; [ -d /run/systemd/system ] && echo systemd || echo nosystemd; sudo -n true 2>/dev/null && echo sudo || echo nosudo", 40).await?;
    let lines: Vec<&str> = r.out.lines().collect();
    let root = lines.first().map(|l| l.trim() == "0").unwrap_or(false);
    let sudo = r.out.lines().any(|l| l.trim() == "sudo");
    let gpu: Vec<&str> = lines.iter().skip(2).take_while(|l| !matches!(l.trim(), "systemd" | "nosystemd")).copied().filter(|l| *l != "none").collect();
    Ok(json!({
        "ok": r.code == 0, "root": root, "sudo": sudo, "os": lines.get(1).map(|s| s.trim()).unwrap_or(""),
        "gpu": gpu.join("; "), "systemd": r.out.lines().any(|l| l.trim() == "systemd"),
        "can_admin": root || sudo,
    }))
}

// ---------------------------------------------------------------- setup

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SetupOpts {
    /// Ocadox all the time on the server too.
    pub server: bool,
    pub repo: String,
    pub models: Option<String>,
    pub servers: String,
    pub llamacpp_models: String,
    pub vllm_model: String,
    pub images: Option<bool>,
    /// Sign in to Tailscale without a browser (not saved).
    pub ts_authkey: String,
}

fn env_line(o: &SetupOpts) -> String {
    let mut e: Vec<String> = vec![];
    let mut put = |k: &str, v: &str| e.push(format!("{k}={}", sq(v)));
    if o.server {
        put("SERVER", "1");
    }
    if !o.repo.trim().is_empty() {
        put("REPO", o.repo.trim());
    }
    if let Some(m) = &o.models {
        put("MODELS", m.trim());
    }
    if !o.servers.trim().is_empty() {
        put("SERVERS", o.servers.trim());
    }
    if !o.llamacpp_models.trim().is_empty() {
        put("LLAMACPP_MODELS", o.llamacpp_models.trim());
    }
    if !o.vllm_model.trim().is_empty() {
        put("VLLM_MODEL", o.vllm_model.trim());
    }
    if o.images == Some(false) {
        put("IMAGES", "0");
    }
    if !o.ts_authkey.trim().is_empty() {
        put("TS_AUTHKEY", o.ts_authkey.trim());
    }
    e.join(" ")
}

/// Terminal colours out of a line (the script's output is shown in the app).
pub fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// The script to run: the one shipped with Ocadox (OCADOX_VPS_SCRIPT points
/// elsewhere, for testing).
fn script() -> Vec<u8> {
    std::env::var("OCADOX_VPS_SCRIPT").ok().and_then(|p| std::fs::read(p).ok()).unwrap_or_else(|| SCRIPT.as_bytes().to_vec())
}

/// A line of the script's output, as an event (links made clickable).
fn emit_line(engine: &Engine, id: &str, l: &str) {
    let l = &plain(l);
    let link = l.split_whitespace().find(|w| w.starts_with("https://login.tailscale.com/")).map(String::from);
    engine.bus.emit(json!({"type": "vps", "id": id, "line": l, "link": link}));
}

fn emit_state(engine: &Engine, id: &str, state: &str, detail: &str) {
    engine.bus.emit(json!({"type": "vps", "id": id, "state": state, "detail": detail}));
}

/// Set the server up (in the background): run the script, reboot once if
/// the driver needs it and carry on, then add it as a machine.
pub fn setup(engine: Arc<Engine>, id: &str, opts: SetupOpts) -> Result<()> {
    let v = get(id)?;
    {
        let mut running = engine.vps_jobs.lock().unwrap();
        if !running.insert(v.id.clone()) {
            bail!("{} is already being set up.", v.id);
        }
    }
    tokio::spawn(async move {
        let r = setup_inner(&engine, &v, &opts).await;
        engine.vps_jobs.lock().unwrap().remove(&v.id);
        match r {
            Ok(msg) => emit_state(&engine, &v.id, "done", &msg),
            Err(e) => emit_state(&engine, &v.id, "failed", &e.to_string()),
        }
    });
    Ok(())
}

async fn setup_inner(engine: &Arc<Engine>, v: &Vps, opts: &SetupOpts) -> Result<String> {
    emit_state(engine, &v.id, "checking", &format!("Logging in to {}…", v.host));
    let c = check(v).await?;
    if c["can_admin"] != true {
        bail!("{} can log in but isn't root and can't use sudo without a password. Log in as root (or give {} passwordless sudo) and try again.", v.user, v.user);
    }
    if opts.server && c["systemd"] != true {
        bail!("Ocadox all the time needs a VPS with systemd; this looks like a container (a pod). Set it up for models only.");
    }
    let mut v = v.clone();
    for round in 0..3 {
        emit_state(engine, &v.id, "running", if round == 0 { "Setting up the server…" } else { "Carrying on after the reboot…" });
        let script = script();
        let cmd = as_root(&v, &format!("cat > /tmp/ocadox-gpu-node.sh && {} sh /tmp/ocadox-gpu-node.sh", env_line(opts)));
        let mut reboot = false;
        let mut result: Option<Value> = None;
        let r = run(&v, &cmd, Some(&script), 4 * 3600, |l| {
            if l.trim() == "OCADOX-REBOOT" {
                reboot = true;
            } else if let Some(j) = l.strip_prefix("OCADOX-RESULT ") {
                result = serde_json::from_str(j).ok();
            } else {
                emit_line(engine, &v.id, l);
            }
        })
        .await?;
        if reboot {
            emit_state(engine, &v.id, "rebooting", "Restarting the server for its new GPU driver…");
            // (OCADOX_VPS_NO_REBOOT: the tests run against this computer.)
            if std::env::var_os("OCADOX_VPS_NO_REBOOT").is_none() {
                let _ = run_quiet(&v, &as_root(&v, "(sleep 2; reboot) >/dev/null 2>&1 &"), 30).await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            let mut back = false;
            for _ in 0..40 {
                if check(&v).await.map(|c| c["ok"] == true).unwrap_or(false) {
                    back = true;
                    break;
                }
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
            if !back {
                bail!("{} didn't come back after the reboot within 10 minutes. Once it's up, set it up again: it carries on where it stopped.", v.host);
            }
            continue;
        }
        if r.code != 0 {
            let last = r.last();
            bail!("The setup stopped: {last}");
        }
        let res = result.ok_or_else(|| anyhow!("The setup finished but didn't report its address. See its output above."))?;
        let s = |k: &str| res[k].as_str().unwrap_or("").to_string();
        v.tailscale = s("tailscale");
        v.node = s("node");
        v.token = s("token");
        v.ocadox = s("ocadox");
        v.workspace = s("workspace");
        v.k80 = res["k80"] == "yes";
        v.servers = s("servers");
        update(&v)?;
        // Add it as a machine, over Tailscale.
        emit_state(engine, &v.id, "adding", "Adding it to your machines over Tailscale…");
        return match crate::cluster::add(engine, &v.node, &v.token).await {
            Ok(m) => Ok(format!(
                "Done. {} is one of your machines, with {} model(s){}.",
                m["name"].as_str().unwrap_or(&v.id),
                m["models"].as_array().map(|a| a.len()).unwrap_or(0),
                if v.ocadox.is_empty() { String::new() } else { format!("; Ocadox runs there all the time at {}", v.ocadox) }
            )),
            Err(e) => Ok(format!("The server is set up, but this computer couldn't reach it over Tailscale ({e}). Install Tailscale here and sign in with the same account, then add it: Limits > Machines > Add a machine, {} with token {}.", v.node, v.token)),
        };
    }
    bail!("The setup kept asking for a reboot. Check the driver on the server (nvidia-smi).")
}

// ---------------------------------------------------------------- manage

/// The server's GPU, services, models and disk.
pub async fn status(v: &Vps) -> Result<Value> {
    let script = r#"
echo "gpu=$(nvidia-smi --query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu --format=csv,noheader,nounits 2>/dev/null | tr '\n' ';')"
for s in tailscaled docker ollama ocadox-node ocadox ocadox-llama-swap; do x=$(systemctl is-enabled $s 2>/dev/null | head -1); y=$(systemctl is-active $s 2>/dev/null | head -1); [ -n "$x" ] && [ "$x" != not-found ] && echo "svc_$s=${y:-inactive}"; done
for c in ollama37 ocadox-vllm; do x=$(docker inspect -f '{{.State.Status}}' $c 2>/dev/null | head -1); [ -n "$x" ] && echo "ctr_$c=$x"; done
echo "disk=$(df -h / | awk 'NR==2{print $4" free of "$2}')"
echo "ts=$(tailscale ip -4 2>/dev/null | head -1)"
echo "ocadox=$( (ocadox --version || /usr/local/bin/ocadox --version) 2>/dev/null | head -1)"
TS=$(tailscale ip -4 2>/dev/null | head -1)
if [ "$(docker inspect -f '{{.State.Status}}' ollama37 2>/dev/null)" = running ]; then
  docker exec ollama37 ollama list 2>/dev/null | tail -n +2 | awk '{print "model=ollama " $1 " " $3 $4}'
elif command -v ollama >/dev/null; then
  OLLAMA_HOST=${TS:-127.0.0.1}:11434 ollama list 2>/dev/null | tail -n +2 | awk '{print "model=ollama " $1 " " $3 $4}'
fi
ls /var/lib/ocadox-models/*.gguf 2>/dev/null | while read f; do echo "model=llamacpp $(basename "$f" .gguf) $(du -h "$f" | cut -f1)"; done
"#;
    let r = run_quiet(v, &as_root(v, script), 60).await?;
    let mut out = json!({"id": v.id, "host": v.host, "tailscale": v.tailscale, "ocadox_url": v.ocadox, "services": {}, "models": []});
    for l in r.out.lines() {
        let Some((k, val)) = l.split_once('=') else { continue };
        let val = val.trim();
        match k {
            "gpu" => out["gpu"] = json!(val.trim_end_matches(';')),
            "disk" | "ts" | "ocadox" => out[if k == "ocadox" { "ocadox_version" } else { k }] = json!(val),
            "model" => {
                let p: Vec<&str> = val.splitn(3, ' ').collect();
                if let Some(a) = out["models"].as_array_mut() {
                    a.push(json!({"server": p.first(), "name": p.get(1), "size": p.get(2)}));
                }
            }
            _ if k.starts_with("svc_") || k.starts_with("ctr_") => {
                // Only what's installed there (the script reports nothing for the rest).
                let name = k.trim_start_matches("svc_").trim_start_matches("ctr_");
                out["services"][name] = json!(val);
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Pull or remove a model there. Ollama names (qwen3:14b) go to Ollama
/// (ollama37 on a K80); GGUF files (owner/repo/file.gguf) to llama.cpp.
pub async fn model(engine: &Arc<Engine>, v: &Vps, action: &str, name: &str) -> Result<Value> {
    let name = name.trim();
    if name.is_empty() || name.contains(['\'', '"', ';', '&', '|', '`', '$', ' ']) {
        bail!("Give a model name, like qwen3:14b, or a GGUF file as owner/repo/file.gguf.");
    }
    let gguf = name.ends_with(".gguf");
    let ollama = "if [ \"$(docker inspect -f '{{.State.Status}}' ollama37 2>/dev/null)\" = running ]; then docker exec ollama37 ollama {}; else OLLAMA_HOST=$(tailscale ip -4 | head -1):11434 ollama {}; fi".to_string();
    let cmd = match (action, gguf) {
        ("pull", false) => ollama.replace("{}", &format!("pull {name}")),
        ("remove", false) => ollama.replace("{}", &format!("rm {name}")),
        ("pull", true) => {
            // Add it to llama-swap's list by running the setup's llama.cpp step again with it.
            let list = format!("{} {name}", existing_gguf_specs(v).await?.join(" "));
            format!("cat > /tmp/ocadox-gpu-node.sh && SERVERS='llamacpp' MODELS='' LLAMACPP_MODELS={} sh /tmp/ocadox-gpu-node.sh", sq(list.trim()))
        }
        ("remove", true) => {
            let file = name.rsplit('/').next().unwrap_or(name);
            format!("rm -f /var/lib/ocadox-models/{file} && sed -i '/\"{stem}\":/,+3d' /etc/ocadox/llama-swap.yaml && sed -i '\\|/{file}$|d' /etc/ocadox/gguf-sources && systemctl restart ocadox-llama-swap", stem = file.trim_end_matches(".gguf"))
        }
        _ => bail!("Choose pull or remove."),
    };
    let s = script();
    let input = (action == "pull" && gguf).then_some(s.as_slice());
    let id = v.id.clone();
    let r = run(v, &as_root(v, &cmd), input, 3 * 3600, |l| emit_line(engine, &id, l)).await?;
    if r.code != 0 {
        bail!("That didn't work: {}", r.last());
    }
    refresh_machine(engine, v).await;
    status(v).await
}

/// The GGUF files llama-swap serves, as the setup's owner/repo/file specs
/// (from its download URLs in the config).
async fn existing_gguf_specs(v: &Vps) -> Result<Vec<String>> {
    let r = run_quiet(v, &as_root(v, "cat /etc/ocadox/gguf-sources 2>/dev/null"), 30).await?;
    let mut specs: Vec<String> = r.out.lines().map(str::trim).filter(|l| l.ends_with(".gguf") && l.matches('/').count() >= 2 && !l.contains(' ')).map(String::from).collect();
    specs.dedup();
    Ok(specs)
}

/// After models change there, update this computer's list of its models.
async fn refresh_machine(engine: &Arc<Engine>, v: &Vps) {
    if !v.node.is_empty() && !v.token.is_empty() {
        let _ = crate::cluster::add(engine, &v.node, &v.token).await;
    }
}

/// Restart a service there, or update Ocadox on it.
pub async fn service(v: &Vps, action: &str, what: &str) -> Result<String> {
    let cmd = match (action, what) {
        ("update", _) => "curl -fsSL https://raw.githubusercontent.com/kennethyork/Ocadox/main/install.sh | OCADOX_DIR=/usr/local/bin sh && systemctl restart ocadox-node && (systemctl is-enabled ocadox >/dev/null 2>&1 && systemctl restart ocadox || true)".to_string(),
        ("restart", "ollama37") => "docker restart ollama37".into(),
        ("restart", "vllm") => "docker restart ocadox-vllm".into(),
        ("restart", s @ ("ollama" | "ocadox" | "ocadox-node" | "ocadox-llama-swap" | "tailscaled")) => format!("systemctl restart {s}"),
        ("reboot", _) => "(sleep 2; reboot) >/dev/null 2>&1 &".into(),
        _ => bail!("Ocadox can restart ollama, ollama37, vllm, ocadox, ocadox-node, ocadox-llama-swap or tailscaled, update Ocadox, or reboot."),
    };
    let r = run_quiet(v, &as_root(v, &cmd), 600).await?;
    if r.code != 0 {
        bail!("That didn't work: {}", r.last());
    }
    Ok(match action {
        "update" => format!("Updated Ocadox on {}.", v.id),
        "reboot" => format!("{} is restarting.", v.id),
        _ => format!("Restarted {what} on {}.", v.id),
    })
}

/// The last lines of a service's log there.
pub async fn logs(v: &Vps, what: &str) -> Result<String> {
    let cmd = match what {
        "ollama37" => "docker logs --tail 200 ollama37".to_string(),
        "vllm" => "docker logs --tail 200 ocadox-vllm".into(),
        s @ ("ollama" | "ocadox" | "ocadox-node" | "ocadox-llama-swap" | "tailscaled" | "docker") => format!("journalctl -u {s} -n 200 --no-pager"),
        _ => bail!("Logs are there for ollama, ollama37, vllm, ocadox, ocadox-node, ocadox-llama-swap, tailscaled and docker."),
    };
    Ok(run_quiet(v, &as_root(v, &cmd), 60).await?.out)
}

// ---------------------------------------------------------------- push and pull

/// The server's copy of a project: ~/ocadox/projects/<folder name>.
fn remote_dir(project: &Path) -> String {
    let name = project.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "project".into());
    format!("ocadox/projects/{}", slug(&name))
}

async fn git(dir: &Path, args: &[&str], ssh_cmd: Option<&str>) -> Result<crate::proc::Output> {
    let mut c = tokio::process::Command::new("git");
    crate::proc::no_window(&mut c);
    c.args(args).current_dir(dir);
    if let Some(s) = ssh_cmd {
        c.env("GIT_SSH_COMMAND", s);
    }
    let o = c.output().await.context("Couldn't run git")?;
    Ok(crate::proc::Output { code: o.status.code().unwrap_or(-1), out: String::from_utf8_lossy(&o.stdout).into(), err: String::from_utf8_lossy(&o.stderr).into(), timed_out: false })
}

/// Send this project and what the brain learned to the server's Ocadox, and
/// make that project the one it works on.
pub async fn push(engine: &Arc<Engine>, v: &Vps) -> Result<Value> {
    if v.ocadox.is_empty() {
        bail!("Ocadox doesn't run all the time on {} yet. Set it up with \"Ocadox all the time\" first.", v.id);
    }
    let ws = PathBuf::from(engine.cfg.read().unwrap().workspace.clone());
    if !ws.join(".git").exists() {
        bail!("This project isn't a git repository, so there's nothing to push. Run `git init` and commit first.");
    }
    let dirty = !git(&ws, &["status", "--porcelain", "--untracked-files=no"], None).await?.out.trim().is_empty();
    let branch = git(&ws, &["rev-parse", "--abbrev-ref", "HEAD"], None).await?.out.trim().to_string();
    if branch.is_empty() || branch == "HEAD" {
        bail!("This project has no commits yet (or isn't on a branch). Commit first.");
    }
    let rdir = remote_dir(&ws);
    let home = run_quiet(v, "echo $HOME", 30).await?.out.trim().to_string();
    let abs = format!("{home}/{rdir}");
    // A repository there that takes pushes into its working copy.
    let prep = format!(
        "mkdir -p {d} && cd {d} && ([ -d .git ] || git init -q) && git config receive.denyCurrentBranch updateInstead && (git rev-parse --verify -q HEAD >/dev/null || git symbolic-ref HEAD refs/heads/{b})",
        d = sq(&abs),
        b = branch
    );
    let r = run_quiet(v, &prep, 60).await?;
    if r.code != 0 {
        bail!("Couldn't make the project's folder there: {}", r.last());
    }
    let url = format!("ssh://{}@{}:{}{}", v.user, v.host, v.port, abs);
    let g = git(&ws, &["push", &url, &format!("HEAD:refs/heads/{branch}")], Some(&git_ssh_command(v)?)).await?;
    if g.code != 0 {
        let why = g.err.trim();
        let low = why.to_lowercase();
        if ["updateinstead", "working tree", "working directory", "unstaged", "dirty", "would be overwritten"].iter().any(|k| low.contains(k)) {
            bail!("The server's copy has changes of its own that aren't committed. Merge or drop them in the server's Ocadox, then push again.");
        }
        if low.contains("non-fast-forward") || low.contains("fetch first") || low.contains("rejected") {
            bail!("The server's copy has commits this one doesn't. Pull them first (Pull from the server), then push.");
        }
        bail!("git push to the server failed: {}", why.lines().find(|l| l.contains("error") || l.contains("fatal")).unwrap_or(why));
    }
    // What the brain learned (scores, lessons, commands), not this computer's model list.
    let parts = crate::pack::Parts { lineup: false, adapters: false, ..crate::pack::Parts::all() };
    let packed = crate::pack::export(engine, &format!("to-{}", v.id), "From your PC", parts)?;
    let file = PathBuf::from(packed["path"].as_str().unwrap_or(""));
    let bytes = std::fs::read(&file)?;
    let _ = std::fs::remove_file(&file);
    let main_ws = if v.workspace.is_empty() { format!("{home}/ocadox/projects/main") } else { v.workspace.clone() };
    let cmd = format!(
        "cat > /tmp/ocadox-brain.ocadoxpack && cd {d} && ([ -f ocadox.config.json ] || cp {main}/ocadox.config.json . 2>/dev/null || OLLAMA_HOST=$(tailscale ip -4 | head -1):11434 ocadox setup --yes --only-pulled --workspace={d} >/dev/null) && ocadox pack import /tmp/ocadox-brain.ocadoxpack --yes --no-lineup --no-adapters --workspace={d} >/dev/null && rm -f /tmp/ocadox-brain.ocadoxpack",
        d = sq(&abs),
        main = sq(&main_ws)
    );
    let r = run(v, &cmd, Some(&bytes), 600, |_| {}).await?;
    if r.code != 0 {
        bail!("The project is there, but bringing over the brain didn't work: {}", r.last());
    }
    // The server's Ocadox works on this project now.
    let switch = format!(
        "f=/etc/systemd/system/ocadox.service; [ -f $f ] || {{ echo \"Ocadox is not running as a service there: set it up with Ocadox all the time.\"; exit 1; }}; sed -i 's|^WorkingDirectory=.*|WorkingDirectory={d}|; s|--workspace=[^ ]*|--workspace={d}|' $f && systemctl daemon-reload && systemctl restart ocadox",
        d = abs
    );
    let r = run_quiet(v, &as_root(v, &switch), 120).await?;
    if r.code != 0 {
        bail!("Pushed, but couldn't switch the server's Ocadox to it: {}", r.last());
    }
    let mut v2 = v.clone();
    v2.workspace = abs.clone();
    update(&v2)?;
    Ok(json!({
        "project": abs, "branch": branch, "dirty": dirty,
        "message": format!("Pushed {branch} and what your brain learned to {}; its Ocadox works on {} now.{}", v.id, abs, if dirty { " Changes you haven't committed stayed here." } else { "" }),
    }))
}

/// Bring the server's work on this project back here (fast-forward only;
/// otherwise it lands in the branch `vps/<id>` for you to merge), and what
/// its brain learned since.
pub async fn pull(engine: &Arc<Engine>, v: &Vps) -> Result<Value> {
    let ws = PathBuf::from(engine.cfg.read().unwrap().workspace.clone());
    if !ws.join(".git").exists() {
        bail!("This project isn't a git repository.");
    }
    let branch = git(&ws, &["rev-parse", "--abbrev-ref", "HEAD"], None).await?.out.trim().to_string();
    let home = run_quiet(v, "echo $HOME", 30).await?.out.trim().to_string();
    let abs = format!("{home}/{}", remote_dir(&ws));
    let url = format!("ssh://{}@{}:{}{}", v.user, v.host, v.port, abs);
    let ssh = git_ssh_command(v)?;
    let target = format!("vps/{}", v.id);
    let f = git(&ws, &["fetch", &url, &format!("+refs/heads/{branch}:refs/heads/{target}")], Some(&ssh)).await?;
    if f.code != 0 {
        bail!("Couldn't fetch from the server: {}", f.err.trim().lines().last().unwrap_or(""));
    }
    let m = git(&ws, &["merge", "--ff-only", &target], None).await?;
    let merged = m.code == 0;
    // What its brain learned there.
    let cmd = format!("cd {d} && ocadox pack export from-vps --no-adapters --no-lineup --workspace={d} >/dev/null && cat from-vps.ocadoxpack && rm -f from-vps.ocadoxpack", d = sq(&abs));
    let a = ssh_args(v)?;
    let out = tokio::process::Command::new(&a[0]).args(&a[1..]).arg(cmd).output().await?;
    let mut brain = false;
    if out.status.success() && out.stdout.len() > 100 {
        let tmp = std::env::temp_dir().join(format!("ocadox-from-{}.ocadoxpack", v.id));
        std::fs::write(&tmp, &out.stdout)?;
        let parts = crate::pack::Parts { lineup: false, adapters: false, ..crate::pack::Parts::all() };
        brain = crate::pack::import(engine, &tmp, parts).await.is_ok();
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(json!({
        "merged": merged, "branch": target, "brain": brain,
        "message": if merged {
            format!("Brought the server's work on {branch} here{}.", if brain { ", and what its brain learned" } else { "" })
        } else {
            format!("The server's work is in the branch {target}: it doesn't fast-forward onto your {branch}, so merge it when you're ready (git merge {target}){}.", if brain { ". What its brain learned is here" } else { "" })
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_and_names() {
        assert_eq!(sq("it's"), "'it'\\''s'");
        assert_eq!(slug("My K80 VPS!"), "my-k80-vps");
        let v = Vps { user: "ken".into(), ..Default::default() };
        assert_eq!(as_root(&v, "echo 'hi'"), "sudo -n sh -c 'echo '\\''hi'\\'''");
        let r = Vps { user: "root".into(), ..Default::default() };
        assert_eq!(as_root(&r, "echo hi"), "echo hi");
        assert_eq!(remote_dir(Path::new("/home/ken/Block Worlds")), "ocadox/projects/block-worlds");
        let o = SetupOpts { server: true, repo: "https://x/y.git".into(), models: Some(String::new()), ts_authkey: "tskey-a'b".into(), ..Default::default() };
        let e = env_line(&o);
        assert!(e.contains("SERVER='1'") && e.contains("REPO='https://x/y.git'") && e.contains("MODELS=''") && e.contains("TS_AUTHKEY='tskey-a'\\''b'"), "{e}");
    }

    #[test]
    fn colours_come_out() {
        assert_eq!(plain("\u{1b}[31mno GPU\u{1b}[0m here"), "no GPU here");
        assert_eq!(plain("\u{1b}[1mDone.\u{1b}[0m"), "Done.");
    }

    #[test]
    fn the_script_reports_what_ocadox_reads() {
        assert!(SCRIPT.contains("OCADOX-REBOOT") && SCRIPT.contains("OCADOX-RESULT"));
    }
}
