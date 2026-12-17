//! Running processes without blocking the runtime.

use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

#[derive(Debug, Clone, Default)]
pub struct Output {
    pub code: i32,
    pub out: String,
    pub err: String,
    pub timed_out: bool,
}

const MAX_BYTES: usize = 200_000;

/// Windows: start the program without a console window. The desktop app has no
/// console, so without this every command Ocadox runs pops up its own window.
#[cfg_attr(not(windows), allow(dead_code))]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

pub fn no_window_std(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Run `argv` in `cwd`, with a timeout. Output past 200 KB is cut.
pub async fn run(argv: &[String], cwd: Option<&str>, timeout: Duration) -> Output {
    let Some((prog, rest)) = argv.split_first() else {
        return Output { code: 127, err: "empty command".into(), ..Default::default() };
    };
    let mut cmd = Command::new(prog);
    no_window(&mut cmd)
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Output { code: 127, err: format!("could not start {prog}: {e}"), ..Default::default() },
    };
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let read = async {
        let mut a = Vec::new();
        let mut b = Vec::new();
        let _ = tokio::join!(so.read_to_end(&mut a), se.read_to_end(&mut b));
        let status = child.wait().await;
        (a, b, status)
    };
    match tokio::time::timeout(timeout, read).await {
        Ok((a, b, status)) => Output {
            code: status.ok().and_then(|s| s.code()).unwrap_or(-1),
            out: clip(String::from_utf8_lossy(&a).into_owned()),
            err: clip(String::from_utf8_lossy(&b).into_owned()),
            timed_out: false,
        },
        Err(_) => Output { code: 124, err: "timed out".into(), timed_out: true, ..Default::default() },
    }
}

pub async fn run_str(argv: &[&str], cwd: Option<&str>, secs: u64) -> Output {
    let v: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    run(&v, cwd, Duration::from_secs(secs)).await
}

fn clip(mut s: String) -> String {
    if s.len() > MAX_BYTES {
        let mut cut = MAX_BYTES;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("\n[output truncated]");
    }
    s
}

/// Find an executable on PATH.
pub fn which(bin: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    let exts: &[&str] = if cfg!(windows) { &["", ".exe", ".cmd", ".bat"] } else { &[""] };
    for dir in std::env::split_paths(&path) {
        for ext in exts {
            let p = dir.join(format!("{bin}{ext}"));
            if p.is_file() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// The shell agent commands run in: bash on Linux and macOS; on Windows, Git
/// Bash if it's installed, otherwise PowerShell.
pub fn shell(command: &str) -> Vec<String> {
    if cfg!(windows) {
        let git_bash = r"C:\Program Files\Git\bin\bash.exe";
        if let Some(b) = which("bash").or_else(|| std::path::Path::new(git_bash).is_file().then(|| git_bash.to_string())) {
            return vec![b, "-lc".into(), command.into()];
        }
        return vec!["powershell".into(), "-NoProfile".into(), "-Command".into(), command.into()];
    }
    vec!["bash".into(), "-lc".into(), command.into()]
}
