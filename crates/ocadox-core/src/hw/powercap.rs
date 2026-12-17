//! Setting the GPU's power cap (`nvidia-smi -pl`), which needs root on Linux
//! and an administrator on Windows. Setup asks once, then Ocadox can set it
//! from then on without asking again:
//!
//! - Linux: a small root-owned helper, `/usr/local/sbin/ocadox-gpu-power`, that
//!   takes one number and runs `nvidia-smi -pl` with it, and a sudoers rule
//!   that lets you run only that helper without a password
//!   (`/etc/sudoers.d/zz-ocadox-gpu-power`, checked with `visudo` first).
//! - Windows: a scheduled task, "Ocadox GPU power cap", that runs with the
//!   highest privileges. It reads the wattage Ocadox wants from a file in your
//!   profile, accepts only a number, and runs nvidia-smi -pl with it. Ocadox
//!   starts it with `schtasks /run`, which needs no prompt once it exists.
//!
//! - macOS: Macs have no NVIDIA GPU, so there's no wattage to cap. A cap
//!   turns on Low Power Mode instead (`pmset -a lowpowermode 1`), which
//!   lowers the Apple GPU's power and heat, and no cap turns it off. It's
//!   allowed the same way as on Linux: a helper that only runs that, and a
//!   sudoers rule for it.
//!
//! No cap (0) puts an NVIDIA card back to its default limit.
//!
//! Running Ocadox as root or as an administrator works without either.

use crate::proc;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

pub const TASK: &str = "Ocadox GPU power cap";
// Named to sort last: sudo uses the last rule that matches, so a broader
// rule for you in another file must not come after this one.
pub const SUDOERS: &str = "/etc/sudoers.d/zz-ocadox-gpu-power";
pub const HELPER: &str = "/usr/local/sbin/ocadox-gpu-power";

fn nvidia_smi() -> Option<String> {
    proc::which("nvidia-smi")
}

/// The file the Windows task reads the wattage from.
fn watts_file() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Ocadox").join("gpu-power-limit.txt")
}

fn valid(watts: u64) -> Result<String> {
    if !(50..=1000).contains(&watts) {
        bail!("A power cap of {watts} W isn't something a GPU takes; pick 50 to 1000 W.");
    }
    Ok(watts.to_string())
}

/// The sudoers line: only the helper, which takes nothing but a number.
pub fn sudoers_rule(user: &str) -> String {
    format!("# Lets Ocadox set the GPU power cap without a password, through {HELPER}.\n{user} ALL=(root) NOPASSWD: {HELPER}\n")
}

fn is_mac() -> bool {
    cfg!(target_os = "macos")
}

/// The macOS helper: `on` or `off` for Low Power Mode, and nothing else.
pub fn mac_helper_script() -> String {
    "#!/bin/sh\n# Installed by Ocadox (ocadox setup power). Turns Low Power Mode on or off, and nothing else.\ncase \"$#:$1\" in\n  1:--check) exit 0 ;;\n  1:on) exec /usr/bin/pmset -a lowpowermode 1 ;;\n  1:off) exec /usr/bin/pmset -a lowpowermode 0 ;;\n  *) echo \"usage: ocadox-gpu-power on|off\" >&2; exit 2 ;;\nesac\n".into()
}

/// The Linux helper: exactly one argument, a number, passed to nvidia-smi -pl.
pub fn helper_script(nvsmi: &str) -> String {
    format!("#!/bin/sh\n# Installed by Ocadox (ocadox setup power). Sets the GPU power cap, and nothing else.\ncase \"$#:$1\" in\n  1:--check) exit 0 ;;\n  1:[0-9][0-9]|1:[0-9][0-9][0-9]|1:[0-9][0-9][0-9][0-9]) exec {nvsmi} -pl \"$1\" ;;\n  *) echo \"usage: ocadox-gpu-power <watts>\" >&2; exit 2 ;;\nesac\n")
}

/// The script the Windows task runs. It lives in ProgramData, written while
/// elevated, so only an administrator can change it.
pub fn task_script(nvsmi: &str) -> String {
    format!(
        r#"param([string]$WattsFile)
$w = (Get-Content -Raw -LiteralPath $WattsFile).Trim()
if ($w -notmatch '^\d{{2,4}}$') {{ exit 2 }}
& '{}' -pl $w
exit $LASTEXITCODE
"#,
        nvsmi.replace('\'', "''")
    )
}

fn current_user() -> String {
    std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default()
}

/// A power figure the GPU reports, in watts (power.limit, power.default_limit).
async fn query(nvsmi: &str, what: &str) -> Option<f64> {
    let r = proc::run_str(&[nvsmi, &format!("--query-gpu={what}"), "--format=csv,noheader,nounits"], None, 10).await;
    r.out.lines().next()?.trim().parse().ok()
}

async fn sudo_helper_ready() -> bool {
    let root = proc::run_str(&["id", "-u"], None, 5).await.out.trim() == "0";
    root || (std::path::Path::new(HELPER).exists() && proc::run_str(&["sudo", "-n", HELPER, "--check"], None, 10).await.code == 0)
}

/// Whether Ocadox can set the cap without asking, and why not if it can't.
pub async fn status() -> Value {
    if is_mac() {
        if proc::which("pmset").is_none() {
            return json!({"ready": false, "supported": false, "how": "This Mac has no pmset, so there's no power setting to change."});
        }
        let ready = sudo_helper_ready().await;
        return json!({"ready": ready, "supported": true, "mac": true, "how": if ready { "On a Mac, a cap turns on Low Power Mode (no cap turns it off). Allowed by a sudoers rule." } else { "On a Mac, a cap turns on Low Power Mode, which needs your password. Allow it once and Ocadox sets it from then on." }});
    }
    if nvidia_smi().is_none() {
        return json!({"ready": false, "supported": false, "how": "The power cap needs an NVIDIA GPU and nvidia-smi."});
    }
    if cfg!(windows) {
        let r = proc::run_str(&["schtasks", "/query", "/tn", TASK], None, 10).await;
        let ready = r.code == 0;
        json!({"ready": ready, "supported": true, "how": if ready { format!("Set through the \"{TASK}\" task.") } else { "Windows needs an administrator to change it. Allow it once and Ocadox sets it from then on.".into() }})
    } else {
        let ready = sudo_helper_ready().await;
        json!({"ready": ready, "supported": true, "how": if ready { "Allowed by a sudoers rule (or Ocadox runs as root)." } else { "It needs root. Allow it once (your password, once) and Ocadox sets it from then on." }})
    }
}

/// Set the cap, or with `None` take it off. Returns what happened, or why it couldn't.
pub async fn set(watts: Option<f64>) -> Result<String> {
    if is_mac() {
        return set_mac(watts.is_some()).await;
    }
    let nvsmi = nvidia_smi().ok_or_else(|| anyhow!("The GPU power cap needs nvidia-smi, which isn't installed."))?;
    let watts = match watts {
        Some(w) => w,
        // No cap: back to the card's own default.
        None => query(&nvsmi, "power.default_limit").await.ok_or_else(|| anyhow!("Couldn't read the GPU's default power limit, so the cap stays as it is."))?,
    };
    let w = valid(watts.round() as u64)?;
    // As root or an administrator it just works.
    if proc::run_str(&[&nvsmi, "-pl", &w], None, 15).await.code == 0 {
        return Ok(format!("GPU power cap set to {w} W."));
    }
    if cfg!(windows) {
        if proc::run_str(&["schtasks", "/query", "/tn", TASK], None, 10).await.code != 0 {
            bail!("Couldn't set the GPU power cap to {w} W: Windows needs an administrator for it. Run `ocadox setup power` once (or Limits > Allow), and Ocadox sets it from then on.");
        }
        let f = watts_file();
        if let Some(d) = f.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&f, &w)?;
        let r = proc::run_str(&["schtasks", "/run", "/tn", TASK], None, 15).await;
        if r.code != 0 {
            bail!("Couldn't start the \"{TASK}\" task: {}", r.err.trim());
        }
        // The task runs on its own; wait for the GPU to report the new cap.
        for _ in 0..16 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if query(&nvsmi, "power.limit").await.map(|l| (l - watts).abs() < 1.5) == Some(true) {
                return Ok(format!("GPU power cap set to {w} W."));
            }
        }
        bail!("Asked the \"{TASK}\" task for {w} W, but the GPU doesn't report it yet. The card may not allow that value (nvidia-smi -q -d POWER shows its range).");
    }
    let r = proc::run_str(&["sudo", "-n", HELPER, &w], None, 15).await;
    if r.code == 0 {
        return Ok(format!("GPU power cap set to {w} W."));
    }
    if r.err.contains("password") || r.err.contains("not allowed") || r.err.contains("sudoers") || r.err.contains("a terminal") {
        bail!("Couldn't set the GPU power cap to {w} W: it needs root. Run `ocadox setup power` once (or Limits > Allow), and Ocadox sets it from then on.");
    }
    bail!("Couldn't set the GPU power cap to {w} W: {}", format!("{} {}", r.out.trim(), r.err.trim()).trim());
}

async fn set_mac(on: bool) -> Result<String> {
    let what = if on { "on" } else { "off" };
    let done = format!("Low Power Mode is {what}{}.", if on { " (the Mac's way of capping power)" } else { "" });
    if proc::run_str(&["pmset", "-a", "lowpowermode", if on { "1" } else { "0" }], None, 15).await.code == 0 {
        return Ok(done);
    }
    let r = proc::run_str(&["sudo", "-n", HELPER, what], None, 15).await;
    if r.code == 0 {
        return Ok(done);
    }
    bail!("Couldn't turn Low Power Mode {what}: it needs your password. Run `ocadox setup power` once (or Limits > Allow), and Ocadox sets it from then on.");
}

/// Allow Ocadox to set the cap from now on. `terminal`: ask for the password in
/// this terminal (the CLI); otherwise use a graphical prompt (pkexec, UAC).
pub async fn allow(terminal: bool) -> Result<String> {
    let st = status().await;
    if st["ready"] == true {
        return Ok("Ocadox can already set the GPU power cap.".into());
    }
    if st["supported"] != true {
        bail!("{}", st["how"].as_str().unwrap_or("There's no power cap to set on this computer."));
    }
    if is_mac() {
        return allow_sudo(&mac_helper_script(), "pmset -a lowpowermode", terminal).await;
    }
    let nvsmi = nvidia_smi().ok_or_else(|| anyhow!("The power cap needs an NVIDIA GPU and nvidia-smi, which isn't installed."))?;
    if cfg!(windows) {
        allow_windows(&nvsmi).await
    } else {
        if !nvsmi.starts_with('/') || nvsmi.chars().any(|c| !(c.is_ascii_alphanumeric() || "/._-+".contains(c))) {
            bail!("nvidia-smi is at an unusual path ({nvsmi}), so no rule was added.");
        }
        allow_sudo(&helper_script(&nvsmi), "nvidia-smi -pl <watts>", terminal).await
    }
}

/// Linux and macOS: install the helper and a sudoers rule for it, as root.
async fn allow_sudo(helper_text: &str, runs: &str, terminal: bool) -> Result<String> {
    let user = current_user();
    if user.is_empty() || user.chars().any(|c| !(c.is_alphanumeric() || "._-".contains(c))) {
        bail!("Couldn't tell which user you are, so no rule was added.");
    }
    let n = rand::random::<u32>();
    let rule = std::env::temp_dir().join(format!("ocadox-gpu-power-rule-{n}"));
    let helper = std::env::temp_dir().join(format!("ocadox-gpu-power-helper-{n}"));
    std::fs::write(&rule, sudoers_rule(&user))?;
    std::fs::write(&helper, helper_text)?;
    let (r, h) = (rule.to_string_lossy().to_string(), helper.to_string_lossy().to_string());
    // macOS has no "root" group and no install -D.
    let group = if is_mac() { "wheel" } else { "root" };
    let script = format!("visudo -cf '{r}' >/dev/null && mkdir -p /usr/local/sbin /etc/sudoers.d && install -m 0755 -o root -g {group} '{h}' {HELPER} && install -m 0440 -o root -g {group} '{r}' {SUDOERS}");
    let tmp_files = [rule.clone(), helper.clone()];
    let ok = if terminal {
        println!("Adding {HELPER} (it only runs `{runs}`) and a sudoers rule so Ocadox can run it without a password. sudo asks for your password once:");
        tokio::process::Command::new("sudo").args(["sh", "-c", &script]).status().await.map(|s| s.success()).unwrap_or(false)
    } else if is_mac() {
        // The Mac's own password prompt.
        let osa = format!("do shell script \"{}\" with administrator privileges", script.replace('\\', "\\\\").replace('"', "\\\""));
        proc::run_str(&["osascript", "-e", &osa], None, 300).await.code == 0
    } else if proc::which("pkexec").is_some() {
        proc::run_str(&["pkexec", "sh", "-c", &script], None, 300).await.code == 0
    } else {
        tmp_files.iter().for_each(|f| drop(std::fs::remove_file(f)));
        bail!("Run `ocadox setup power` in a terminal: it asks for your password once.");
    };
    tmp_files.iter().for_each(|f| drop(std::fs::remove_file(f)));
    if !ok {
        bail!("The rule wasn't added (the password was cancelled, or sudo isn't set up for you). Nothing changed.");
    }
    Ok(format!("Done. Ocadox can set the GPU power cap from now on ({SUDOERS}). To undo: sudo rm {SUDOERS} {HELPER}"))
}

async fn allow_windows(nvsmi: &str) -> Result<String> {
    let f = watts_file();
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    let who = proc::run_str(&["whoami"], None, 10).await.out.trim().to_string();
    if who.is_empty() {
        bail!("Couldn't tell which user you are, so nothing was set up.");
    }
    let setup = windows_setup_script(nvsmi, &f.to_string_lossy(), &who);
    let tmp = std::env::temp_dir().join(format!("ocadox-gpu-power-setup-{}.ps1", rand::random::<u32>()));
    std::fs::write(&tmp, setup)?;
    let launch = format!(
        "try {{ $p = Start-Process powershell -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','\"{}\"'; exit $p.ExitCode }} catch {{ exit 1223 }}",
        tmp.to_string_lossy().replace('\'', "''")
    );
    let r = proc::run_str(&["powershell", "-NoProfile", "-Command", &launch], None, 300).await;
    let _ = std::fs::remove_file(&tmp);
    if r.code == 1223 {
        bail!("Windows didn't get permission (the prompt was cancelled). Nothing changed.");
    }
    if r.code != 0 || proc::run_str(&["schtasks", "/query", "/tn", TASK], None, 10).await.code != 0 {
        bail!("The task wasn't set up: {}", r.err.trim());
    }
    Ok(format!("Done. Ocadox can set the GPU power cap from now on, through the \"{TASK}\" task. To undo: schtasks /delete /tn \"{TASK}\" /f"))
}

/// What runs elevated, once: the task's script into ProgramData (so only an
/// administrator can change it), and the task, for you, with the highest
/// privileges.
pub fn windows_setup_script(nvsmi: &str, watts_file: &str, who: &str) -> String {
    let q = |s: &str| s.replace('\'', "''");
    // Runs elevated: put the script where only administrators can change it,
    // and register the task for you, with the highest privileges.
    format!(
        r#"$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:ProgramData 'Ocadox'
New-Item -ItemType Directory -Force $dir | Out-Null
$ps1 = Join-Path $dir 'gpu-power.ps1'
if (Test-Path -LiteralPath $ps1) {{ Remove-Item -LiteralPath $ps1 -Force }}
Set-Content -LiteralPath $ps1 -Value @'
{script}'@ -Encoding UTF8
# Only administrators and the system can change it; everyone else can only run it.
icacls $ps1 /setowner '*S-1-5-32-544' | Out-Null
icacls $ps1 /inheritance:r /grant:r '*S-1-5-32-544:F' '*S-1-5-18:F' '*S-1-5-32-545:RX' | Out-Null
$arg = '-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "' + $ps1 + '" -WattsFile "{file}"'
$a = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument $arg
$p = New-ScheduledTaskPrincipal -UserId '{who}' -RunLevel Highest -LogonType Interactive
$s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes 1)
Register-ScheduledTask -TaskName '{task}' -Action $a -Principal $p -Settings $s -Description 'Lets Ocadox set the GPU power cap (nvidia-smi -pl) without asking each time.' -Force | Out-Null
"#,
        script = task_script(nvsmi),
        file = q(&watts_file.replace('"', "")),
        who = q(who),
        task = TASK,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_windows_setup_registers_an_elevated_task() {
        let s = windows_setup_script(r"C:\Windows\System32\nvidia-smi.exe", r"C:\Users\Ken O'Neil\AppData\Local\Ocadox\gpu-power-limit.txt", r"DESK\ken");
        println!("{s}");
        assert!(s.contains("-RunLevel Highest") && s.contains(&format!("-TaskName '{TASK}'")));
        assert!(s.contains(r#"-WattsFile "C:\Users\Ken O''Neil\AppData"#));
        assert!(s.contains("\n'@ -Encoding UTF8") && s.contains("/inheritance:r"));
    }

    #[test]
    fn the_rule_allows_only_the_power_cap() {
        let r = sudoers_rule("ken");
        assert!(r.contains(&format!("ken ALL=(root) NOPASSWD: {HELPER}\n")));
        assert_eq!(r.lines().filter(|l| !l.starts_with('#')).count(), 1);
        assert!(mac_helper_script().contains("1:on) exec /usr/bin/pmset -a lowpowermode 1"));
        assert!(helper_script("/usr/bin/nvidia-smi").contains("exec /usr/bin/nvidia-smi -pl \"$1\""));
        assert!(valid(200).is_ok() && valid(5).is_err() && valid(5000).is_err());
        let s = task_script(r"C:\Windows\System32\nvidia-smi.exe");
        assert!(s.contains(r"'^\d{2,4}$'") && s.contains(r"& 'C:\Windows\System32\nvidia-smi.exe' -pl $w"));
    }
}
