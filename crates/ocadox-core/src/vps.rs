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

/// On a K80: the newest ollama37 build, keeping the container's settings and
/// models (they're in the ollama-data volume). Nothing happens without it.
const OLLAMA37_UPDATE: &str = r#"if docker inspect ollama37 >/dev/null 2>&1; then old=$(docker inspect -f '{{.Image}}' ollama37); docker pull -q dogkeeper886/ollama37:latest >/dev/null; new=$(docker image inspect -f '{{.Id}}' dogkeeper886/ollama37:latest); if [ "$old" != "$new" ]; then ip=$(docker inspect -f '{{range $p, $b := .HostConfig.PortBindings}}{{(index $b 0).HostIp}}{{end}}' ollama37); docker rm -f ollama37 >/dev/null; nvidia-modprobe -u -c=0 2>/dev/null || true; docker run -d --name ollama37 --restart unless-stopped --runtime=nvidia --gpus all -e OLLAMA_HOST=0.0.0.0:11434 -e NVIDIA_VISIBLE_DEVICES=all -v ollama-data:/root/.ollama -p "${ip:-127.0.0.1}:11434:11434" dogkeeper886/ollama37:latest >/dev/null && echo "ollama37 updated to the newest build."; else echo "ollama37 is already the newest build."; fi; fi"#;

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
    let t = parse_target(host);
    let host = t.host;
    let user = t.user.unwrap_or_else(|| if user.trim().is_empty() { "root".to_string() } else { user.trim().to_string() });
    // A port in what was pasted wins over the default.
    let port = t.port.filter(|_| port == 0 || port == 22).unwrap_or(port);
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
    // 0: no port given; keep the one it had.
    v.port = if port != 0 { port } else if v.port != 0 { v.port } else { 22 };
    if !key.trim().is_empty() {
        v.key = key.trim().to_string();
    }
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

/// What someone pastes for a server, read the way they meant it:
/// `203.0.113.5`, `root@203.0.113.5`, `root@203.0.113.5:2222`,
/// `ssh://root@host:2222`, `[2001:db8::5]:2222`, or the whole line a
/// provider's email gives (`ssh -p 2222 root@203.0.113.5`).
#[derive(Debug, PartialEq, Default)]
pub struct Target {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

pub fn parse_target(text: &str) -> Target {
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut port = None;
    let mut user = None;
    let mut addr = "";
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        match w {
            "ssh" | "sudo" => {}
            "-p" => {
                port = words.get(i + 1).and_then(|p| p.parse().ok());
                i += 1;
            }
            "-l" => {
                user = words.get(i + 1).map(|u| u.to_string());
                i += 1;
            }
            "-i" | "-o" | "-J" | "-F" => i += 1,
            _ if w.starts_with("-p") && w[2..].parse::<u16>().is_ok() => port = w[2..].parse().ok(),
            _ if w.starts_with('-') => {}
            _ => addr = w,
        }
        i += 1;
    }
    let mut a = addr.trim_start_matches("ssh://").trim_end_matches('/').to_string();
    if let Some((u, h)) = a.clone().rsplit_once('@') {
        user = Some(u.to_string());
        a = h.to_string();
    }
    if let Some(rest) = a.strip_prefix('[') {
        // [ipv6]:port
        if let Some((h, p)) = rest.split_once(']') {
            port = p.trim_start_matches(':').parse().ok().or(port);
            a = h.to_string();
        }
    } else if a.matches(':').count() == 1 {
        let (h, p) = a.split_once(':').unwrap_or((&a, ""));
        if let Ok(p) = p.parse() {
            port = Some(p);
            a = h.to_string();
        }
    }
    Target { user: user.filter(|u| !u.is_empty()), host: a, port }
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
    ssh_args_with(v, false)
}

/// `password`: log in with the server's password instead of a key (once, to
/// add Ocadox's key).
fn ssh_args_with(v: &Vps, password: bool) -> Result<Vec<String>> {
    let ssh = crate::proc::which("ssh").ok_or_else(no_ssh)?;
    std::fs::create_dir_all(ssh_dir())?;
    let mut a = vec![ssh];
    if password {
        for o in ["BatchMode=no", "PubkeyAuthentication=no", "PreferredAuthentications=password,keyboard-interactive", "NumberOfPasswordPrompts=1"] {
            a.extend(["-o".to_string(), o.to_string()]);
        }
    } else {
        a.extend(["-o".to_string(), "BatchMode=yes".to_string()]);
    }
    a.extend([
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
    ]);
    let own = ssh_dir().join("id_ed25519");
    if password {
    } else if !v.key.is_empty() {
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

/// The one line that adds Ocadox's key, for a provider's web console.
pub fn key_line(public: &str) -> String {
    format!("mkdir -p ~/.ssh && chmod 700 ~/.ssh && echo {} >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys", sq(public))
}

/// Log in once with the server's password and add Ocadox's key, so it never
/// needs the password again. The password goes to ssh through Ocadox itself
/// (see askpass.rs) and isn't kept anywhere.
pub async fn install_key(v: &Vps, password: &str) -> Result<()> {
    let public = key().await?["public"].as_str().unwrap_or_default().to_string();
    if public.is_empty() {
        bail!("Ocadox's SSH key is missing. Try again.");
    }
    let a = ssh_args_with(v, true)?;
    let cmd = format!(
        "umask 077; mkdir -p ~/.ssh && touch ~/.ssh/authorized_keys && (grep -qxF {k} ~/.ssh/authorized_keys || printf '%s\\n' {k} >> ~/.ssh/authorized_keys) && echo OCADOX-KEY-OK",
        k = sq(&public)
    );
    let mut c = tokio::process::Command::new(&a[0]);
    crate::proc::no_window(&mut c);
    c.args(&a[1..]).arg(cmd).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    crate::askpass::give(&mut c, password)?;
    let out = tokio::time::timeout(Duration::from_secs(60), c.output()).await.map_err(|_| anyhow!("{} didn't answer in a minute.", v.host))??;
    let said = String::from_utf8_lossy(&out.stdout);
    if said.contains("OCADOX-KEY-OK") {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    if err.contains("Permission denied") {
        bail!("{}@{} didn't take that password. Check it (your provider's panel can reset it), or paste this line into your provider's web console instead, then connect again.", v.user, v.host);
    }
    if err.trim().is_empty() {
        bail!("Couldn't add Ocadox's key on {}: {}", v.host, plain(said.trim()));
    }
    bail!("{}", ssh_trouble(v, &err))
}

/// Add a server and get Ocadox logged in to it, in one go: what was pasted
/// (an address or a whole ssh line), and the password if the server only
/// has one so far.
pub async fn connect(text: &str, password: &str, name: &str) -> Result<Value> {
    let v = add(text, "", 0, "", name)?;
    let public = key().await?["public"].as_str().unwrap_or_default().to_string();
    let first = check(&v).await;
    let denied = |e: &anyhow::Error| e.to_string().contains("turned down");
    let c = match first {
        Ok(c) => c,
        Err(e) if denied(&e) && !password.is_empty() => {
            if let Err(e) = install_key(&v, password).await {
                return Ok(json!({"vps": v, "ok": false, "need": "password", "public": public, "line": key_line(&public), "message": e.to_string()}));
            }
            check(&v).await?
        }
        Err(e) if denied(&e) => {
            return Ok(json!({
                "vps": v, "ok": false, "need": "password", "public": public, "line": key_line(&public),
                "message": format!("{} doesn't know Ocadox yet. Type its password (only used now, to add Ocadox's key), or paste this line into your provider's web console, then connect again.", v.host),
            }))
        }
        Err(e) => return Err(e),
    };
    let ok = c["can_admin"] == true;
    let message = if ok {
        format!("Connected to {}: {}. GPU: {}.", v.id, c["os"].as_str().unwrap_or("Linux"), c["gpu"].as_str().filter(|g| !g.is_empty()).unwrap_or("none found yet"))
    } else {
        format!("Logged in, but {} isn't root and has no passwordless sudo. Connect as root (root@{}), or give {} passwordless sudo.", v.user, v.host, v.user)
    };
    Ok(json!({"vps": v, "ok": ok, "check": c, "message": message}))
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
    /// A folder on a bigger disk for models, Docker's storage and builds.
    pub data_dir: String,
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
    if !o.data_dir.trim().is_empty() {
        put("DATA_DIR", o.data_dir.trim());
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
if command -v nvidia-smi >/dev/null && ! nvidia-smi -L >/dev/null 2>&1; then echo "gpu_said=$(nvidia-smi 2>&1 | head -1)"; fi
echo "xid79=$(dmesg 2>/dev/null | grep -c 'fallen off the bus')"
echo "pm=$(nvidia-smi --query-gpu=persistence_mode,power.limit --format=csv,noheader,nounits 2>/dev/null | head -1)"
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
            "gpu_said" if !val.is_empty() => out["gpu_trouble"] = json!(crate::hw::gpu::trouble_message(val)),
            "xid79" if val.parse::<u32>().unwrap_or(0) > 0 => {
                out["gpu_dropped"] = json!(format!("The GPU dropped off the bus since the server last started (NVIDIA error 79, {val} time(s) in the kernel log). That's usually heat or power: Ocadox caps a K80's power at every boot; if it keeps happening, ask your provider about cooling and power for the card."))
            }
            "pm" => out["gpu_settings"] = json!(val),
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
        ("update", _) => format!("curl -fsSL https://raw.githubusercontent.com/kennethyork/Ocadox/main/install.sh | OCADOX_DIR=/usr/local/bin sh && systemctl restart ocadox-node && (systemctl is-enabled ocadox >/dev/null 2>&1 && systemctl restart ocadox || true); {}", OLLAMA37_UPDATE),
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
        "update" => {
            let o37 = r.out.lines().rev().find(|l| l.starts_with("ollama37 ")).map(|l| format!(" {l}")).unwrap_or_default();
            format!("Updated Ocadox on {}.{o37}", v.id)
        }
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
    #[test]
    fn a_k80_is_kept_steady_at_every_boot() {
        let s = super::SCRIPT;
        for part in ["nvidia-smi -pm 1", "nvidia-smi -pl $K80_POWER_W", "K80_POWER_W=\"${K80_POWER_W:-110}\"", "WantedBy=multi-user.target"] {
            assert!(s.contains(part), "{part}");
        }
    }

    #[test]
    fn models_and_docker_can_live_on_a_bigger_disk() {
        let o = SetupOpts { data_dir: " /mnt/data ".into(), ..Default::default() };
        assert!(super::env_line(&o).contains("DATA_DIR='/mnt/data'"));
        assert!(!super::env_line(&SetupOpts::default()).contains("DATA_DIR"));
        let s = super::SCRIPT;
        // Refuses a folder on the system disk, moves Docker's storage, and remembers it.
        assert!(s.contains("is on the same disk as the system"));
        // Docker's own folder and containerd's (where newer Dockers keep images),
        // bind-mounted back, with Docker waiting for them at boot.
        assert!(s.contains("for d in /var/lib/docker /var/lib/containerd; do") && s.contains("mount --bind \"$to\" \"$d\""));
        assert!(s.contains("none bind,x-systemd.requires-mounts-for=$DATA_DIR") && s.contains("RequiresMountsFor="));
        // A running container's image layers are unmounted first, or they stay
        // behind on the system disk, hidden under the new mount.
        assert!(s.contains("xargs -r docker stop") && s.contains("umount -l \"$m\""));
        assert!(s.contains("/etc/ocadox/data-dir") && s.contains("MODEL_DIR=\"$BIG/ocadox-models\""));
    }

    #[test]
    fn llama_cpp_for_the_k80_is_the_commit_ollama37_builds() {
        // The newest llama.cpp stopped compiling with CUDA 11.4, the last CUDA
        // for a K80; the commit ollama37 vendors does.
        let s = super::SCRIPT;
        assert!(s.contains("LLAMACPP_K80_FALLBACK=7049736b2dd9011bf819e298b844ebbc4b5afdc9"));
        assert!(s.contains("dogkeeper886/ollama37/main/Makefile.sync"));
        let build = s.lines().find(|l| l.contains("build_k80 https://github.com/ggml-org/llama.cpp")).expect("the llama.cpp build");
        assert!(build.contains("\"$(llamacpp_k80_commit)\""), "{build}");
        // A memory cap on compile jobs, and a fetch of exactly that commit.
        assert!(s.contains("-j\"$JOBS\"") && s.contains("fetch -q --depth 1 origin \"${REF:-HEAD}\""));
        // With the image's GCC 10: its default c++ is GCC 8, and llama-server
        // then fails to link (undefined std::filesystem).
        assert!(s.contains("export CC=/usr/local/bin/gcc CXX=/usr/local/bin/g++"));
        // pipefail only around the build: left on, a missing candidate path in
        // the lookup after it stopped the setup with the program already built.
        let after = &s[s.find("set -o pipefail").expect("pipefail")..];
        assert!(after.find("set +o pipefail").expect("turned off") < after.find("bin=\"\"").expect("the lookup"));
        assert!(s.contains("${DATA_DIR:-/var/cache}/ocadox-k80/$prog"));
    }

    #[test]
    fn ollama37_is_seen_using_the_k80_whatever_case_it_logs() {
        // The newest ollama37 logs "library=CUDA"; older builds wrote "cuda".
        // A case-sensitive check stopped the setup with a working K80.
        let s = super::SCRIPT;
        let line = s.lines().find(|l| l.contains("docker logs ollama37") && l.contains("inference compute")).expect("the GPU check");
        let pattern = "grep -ic 'inference compute.*library=cuda'";
        assert!(line.contains(pattern), "{line}");
        #[cfg(unix)]
        {
            let count = |log: &str| {
                let out = std::process::Command::new("sh").arg("-c").arg(format!("printf '%s\\n' \"$1\" | {pattern} || true")).arg("sh").arg(log).output().expect("sh");
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            };
            assert_eq!(count("level=INFO msg=\"inference compute\" id=GPU-0 library=CUDA compute=3.7"), "1");
            assert_eq!(count("msg=\"inference compute\" id=GPU-0 library=cuda compute=3.7"), "1");
            assert_eq!(count("msg=\"inference compute\" id=cpu library=cpu"), "0");
        }
    }

    #[test]
    fn update_keeps_ollama37_on_the_newest_build() {
        let u = super::OLLAMA37_UPDATE;
        assert!(u.contains("docker pull -q dogkeeper886/ollama37:latest") && u.contains("-v ollama-data:/root/.ollama") && u.contains("nvidia-modprobe -u -c=0"));
        // Same settings as the setup starts it with.
        for part in ["--runtime=nvidia --gpus all", "-e OLLAMA_HOST=0.0.0.0:11434", "--restart unless-stopped"] {
            assert!(u.contains(part) && super::SCRIPT.contains(part), "{part}");
        }
    }

    #[test]
    fn what_people_paste_for_a_server() {
        use super::{parse_target, Target};
        let t = |u: Option<&str>, h: &str, p: Option<u16>| Target { user: u.map(String::from), host: h.into(), port: p };
        assert_eq!(parse_target("203.0.113.5"), t(None, "203.0.113.5", None));
        assert_eq!(parse_target(" root@203.0.113.5 "), t(Some("root"), "203.0.113.5", None));
        assert_eq!(parse_target("root@203.0.113.5:2222"), t(Some("root"), "203.0.113.5", Some(2222)));
        assert_eq!(parse_target("ssh -p 2222 ubuntu@gpu.example.com"), t(Some("ubuntu"), "gpu.example.com", Some(2222)));
        assert_eq!(parse_target("ssh root@203.0.113.5 -p 40022"), t(Some("root"), "203.0.113.5", Some(40022)));
        assert_eq!(parse_target("ssh -i ~/.ssh/id_rsa -p2200 -l admin 10.0.0.9"), t(Some("admin"), "10.0.0.9", Some(2200)));
        assert_eq!(parse_target("ssh://root@[2001:db8::5]:2222/"), t(Some("root"), "2001:db8::5", Some(2222)));
        assert_eq!(parse_target("2001:db8::5"), t(None, "2001:db8::5", None));
        assert!(super::key_line("ssh-ed25519 AAAA ocadox@pc").ends_with(">> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys"));
    }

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
