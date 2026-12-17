//! Giving ssh a password without a terminal. ssh asks the program named in
//! SSH_ASKPASS for it; Ocadox names itself, with the password in an
//! environment variable that only that ssh (and the copy of Ocadox it starts)
//! gets. That copy prints the password and exits before doing anything else:
//! `answer_if_asked()` is the first thing `ocadox` and the desktop app run.
//! The password is never written to disk or kept after the login.

const SECRET: &str = "OCADOX_ASKPASS_SECRET";

/// Call first in `main`: when ssh started this process to ask for the
/// password, answer and exit.
pub fn answer_if_asked() {
    if let Ok(s) = std::env::var(SECRET) {
        println!("{s}");
        std::process::exit(0);
    }
}

/// Make `cmd` (an ssh) get `password` from this program when it asks.
pub fn give(cmd: &mut tokio::process::Command, password: &str) -> anyhow::Result<()> {
    let me = match std::env::var_os("OCADOX_ASKPASS_PROGRAM") {
        Some(p) => std::path::PathBuf::from(p),
        None => std::env::current_exe()?,
    };
    cmd.env("SSH_ASKPASS", me).env("SSH_ASKPASS_REQUIRE", "force").env(SECRET, password);
    // Older ssh only asks the program when there's a display and no terminal.
    if std::env::var_os("DISPLAY").is_none() {
        cmd.env("DISPLAY", ":0");
    }
    Ok(())
}
