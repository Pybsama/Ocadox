//! Reading the GPU on whatever machine Ocadox runs on.
//!
//!   Nvidia         nvidia-smi (Windows, Linux)
//!   AMD on Linux   the amdgpu driver's files in /sys, so ROCm isn't needed;
//!                  rocm-smi for the card's name when it's installed
//!   Apple Silicon  unified memory: the share of RAM macOS lets the GPU use
//!                  (or `iogpu.wired_limit_mb` if you raised it), and the GPU
//!                  load from ioreg. Temperature and power need root, so
//!                  they're left out and the temperature limit doesn't apply.
//!
//! Every reader returns the same shape: name, vram_used_gb, vram_total_gb,
//! util_pct, temp_c, power_w, power_limit_w, vendor, and unified (true when
//! the "VRAM" is shared system memory).

use crate::proc;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    Amd,
    Apple,
    None,
}

pub fn detect() -> Vendor {
    if proc::which("nvidia-smi").is_some() {
        Vendor::Nvidia
    } else if !amd_cards().is_empty() {
        Vendor::Amd
    } else if cfg!(target_os = "macos") && std::env::consts::ARCH == "aarch64" {
        Vendor::Apple
    } else {
        Vendor::None
    }
}

fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

pub async fn read(v: Vendor) -> Value {
    match v {
        Vendor::Nvidia => nvidia().await,
        Vendor::Amd => amd().await,
        Vendor::Apple => apple().await,
        Vendor::None => Value::Null,
    }
}

async fn nvidia() -> Value {
    let r = proc::run_str(
        &["nvidia-smi", "--query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw,power.limit", "--format=csv,noheader,nounits"],
        None,
        5,
    )
    .await;
    if r.code != 0 {
        return Value::Null;
    }
    parse_nvidia_all(&r.out)
}

/// When the NVIDIA driver is installed but can't reach the GPU (it dropped
/// off the bus, overheated, lost power, or the driver doesn't match the card):
/// what nvidia-smi said, in a sentence. None when it answers.
pub async fn nvidia_trouble() -> Option<String> {
    let r = proc::run_str(&["nvidia-smi", "-L"], None, 5).await;
    if r.code == 0 && r.out.contains("GPU ") {
        return None;
    }
    let said = format!("{}\n{}", r.out, r.err);
    Some(trouble_message(&said))
}

pub fn trouble_message(said: &str) -> String {
    let first = said.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no answer");
    if said.contains("Unable to determine the device handle") || said.contains("fallen off the bus") || said.contains("Unknown Error") {
        format!("The GPU stopped answering ({first}). It has most likely dropped off (overheating or power); restart the machine to bring it back.")
    } else if said.contains("couldn't communicate with the NVIDIA driver") || said.contains("NVIDIA driver is not loaded") {
        format!("The NVIDIA driver isn't running ({first}). Restart the machine; if that doesn't help, the driver needs reinstalling.")
    } else if said.contains("No devices were found") {
        format!("The NVIDIA driver finds no GPU ({first}). The driver may not support this card (a K80 needs the 470 driver).")
    } else {
        format!("nvidia-smi can't read the GPU: {first}")
    }
}

/// Every NVIDIA GPU in the machine as one: a Tesla K80 is two 12 GB GPUs on
/// one card, and a model can be split across both, so memory and power add
/// up, temperature is the hottest one, and use is the average.
pub fn parse_nvidia_all(out: &str) -> Value {
    let gpus: Vec<Value> = out.lines().filter(|l| !l.trim().is_empty()).map(parse_nvidia).collect();
    match gpus.len() {
        0 => Value::Null,
        1 => gpus[0].clone(),
        n => {
            let sum = |k: &str| r2(gpus.iter().filter_map(|g| g[k].as_f64()).sum());
            let names: Vec<&str> = gpus.iter().filter_map(|g| g["name"].as_str()).collect();
            let name = if names.iter().all(|x| *x == names[0]) { format!("{n}× {}", names[0]) } else { names.join(" + ") };
            let temp = gpus.iter().filter_map(|g| g["temp_c"].as_f64()).fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t))));
            let limit = gpus.iter().filter_map(|g| g["power_limit_w"].as_f64()).sum::<f64>();
            json!({
                "name": name, "vendor": "nvidia", "unified": false, "gpus": n,
                "vram_used_gb": sum("vram_used_gb"), "vram_total_gb": sum("vram_total_gb"),
                "util_pct": r2(sum("util_pct") / n as f64), "temp_c": temp,
                "power_w": sum("power_w"), "power_limit_w": if limit > 0.0 { json!(limit) } else { Value::Null },
            })
        }
    }
}

pub fn parse_nvidia(line: &str) -> Value {
    let c: Vec<&str> = line.split(',').map(str::trim).collect();
    let f = |i: usize| c.get(i).and_then(|x| x.parse::<f64>().ok());
    json!({
        "name": c.first().copied().unwrap_or("GPU"), "vendor": "nvidia", "unified": false,
        "vram_used_gb": r2(f(1).unwrap_or(0.0) / 1024.0), "vram_total_gb": r2(f(2).unwrap_or(0.0) / 1024.0),
        "util_pct": f(3).unwrap_or(0.0), "temp_c": f(4), "power_w": f(5), "power_limit_w": f(6),
    })
}

/// amdgpu cards in /sys, biggest VRAM first.
fn amd_cards() -> Vec<std::path::PathBuf> {
    let mut cards: Vec<(u64, std::path::PathBuf)> = std::fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("device"))
        .filter(|d| d.join("mem_info_vram_total").is_file())
        .filter_map(|d| Some((std::fs::read_to_string(d.join("mem_info_vram_total")).ok()?.trim().parse().ok()?, d)))
        .collect();
    cards.sort_by_key(|c| std::cmp::Reverse(c.0));
    cards.dedup_by(|a, b| a.1 == b.1);
    cards.into_iter().map(|c| c.1).collect()
}

fn read_num(p: &std::path::Path) -> Option<f64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

async fn amd() -> Value {
    let Some(dev) = amd_cards().into_iter().next() else { return Value::Null };
    let hwmon = std::fs::read_dir(dev.join("hwmon")).into_iter().flatten().flatten().map(|e| e.path()).next();
    let h = |f: &str| hwmon.as_ref().and_then(|p| read_num(&p.join(f)));
    let name = amd_name().await.unwrap_or_else(|| "AMD GPU".into());
    json!({
        "name": name, "vendor": "amd", "unified": false,
        "vram_used_gb": r2(read_num(&dev.join("mem_info_vram_used")).unwrap_or(0.0) / 1073741824.0),
        "vram_total_gb": r2(read_num(&dev.join("mem_info_vram_total")).unwrap_or(0.0) / 1073741824.0),
        "util_pct": read_num(&dev.join("gpu_busy_percent")).unwrap_or(0.0),
        "temp_c": h("temp1_input").map(|t| t / 1000.0),
        "power_w": h("power1_average").or_else(|| h("power1_input")).map(|p| (p / 1e6).round()),
        "power_limit_w": h("power1_cap").map(|p| (p / 1e6).round()),
    })
}

async fn amd_name() -> Option<String> {
    static NAME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    if let Some(n) = NAME.get() {
        return n.clone();
    }
    let mut found = None;
    if proc::which("rocm-smi").is_some() {
        let r = proc::run_str(&["rocm-smi", "--showproductname", "--json"], None, 5).await;
        if let Ok(v) = serde_json::from_str::<Value>(&r.out) {
            found = parse_rocm_name(&v);
        }
    }
    let _ = NAME.set(found.clone());
    found
}

pub fn parse_rocm_name(v: &Value) -> Option<String> {
    let card = v.as_object()?.iter().find(|(k, _)| k.starts_with("card"))?.1.as_object()?;
    ["Card Series", "Card series", "Card SKU", "Card model"].iter().find_map(|k| card.get(*k).and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()).map(String::from))
}

/// How much unified memory Metal lets the GPU use: about two thirds of RAM
/// up to 36 GB, three quarters above, unless `iogpu.wired_limit_mb` is set.
pub fn apple_gpu_gb(ram_gb: f64, wired_limit_mb: Option<f64>) -> f64 {
    match wired_limit_mb.filter(|m| *m > 0.0) {
        Some(mb) => r2(mb / 1024.0),
        None if ram_gb <= 36.0 => r2(ram_gb * 2.0 / 3.0),
        None => r2(ram_gb * 0.75),
    }
}

async fn sysctl(key: &str) -> Option<String> {
    let r = proc::run_str(&["sysctl", "-n", key], None, 5).await;
    (r.code == 0).then(|| r.out.trim().to_string()).filter(|s| !s.is_empty())
}

async fn apple() -> Value {
    let ram_gb = sysctl("hw.memsize").await.and_then(|b| b.parse::<f64>().ok()).unwrap_or(0.0) / 1073741824.0;
    let limit = sysctl("iogpu.wired_limit_mb").await.and_then(|m| m.parse::<f64>().ok());
    let total = apple_gpu_gb(ram_gb, limit);
    let name = sysctl("machdep.cpu.brand_string").await.unwrap_or_else(|| "Apple Silicon".into());
    let io = proc::run_str(&["ioreg", "-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"], None, 5).await.out;
    let (util, used) = parse_ioreg(&io);
    json!({
        "name": name, "vendor": "apple", "unified": true,
        "vram_used_gb": r2(used.unwrap_or(0.0).min(total)), "vram_total_gb": total,
        "util_pct": util.unwrap_or(0.0), "temp_c": null, "power_w": null, "power_limit_w": null,
    })
}

/// GPU load (%) and memory the GPU has in use (GB) from `ioreg`'s
/// PerformanceStatistics.
pub fn parse_ioreg(out: &str) -> (Option<f64>, Option<f64>) {
    let num = |key: &str| {
        let i = out.find(&format!("\"{key}\"="))?;
        let rest = &out[i + key.len() + 3..];
        rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<f64>().ok()
    };
    let util = num("Device Utilization %");
    let used = num("In use system memory").or_else(|| num("Alloc system memory")).map(|b| b / 1073741824.0);
    (util, used)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_dropped_gpu_is_said_plainly() {
        let m = super::trouble_message("Unable to determine the device handle for GPU 0000:04:00.0: Unknown Error\n");
        assert!(m.starts_with("The GPU stopped answering (Unable to determine") && m.contains("restart the machine"), "{m}");
        assert!(super::trouble_message("No devices were found").contains("470 driver"));
        assert!(super::trouble_message("NVIDIA-SMI has failed because it couldn't communicate with the NVIDIA driver.").contains("isn't running"));
    }

    use super::*;

    #[test]
    fn parses_each_vendor() {
        let n = parse_nvidia("NVIDIA GeForce RTX 3090, 1024, 24576, 37, 55, 120.5, 350.00");
        assert_eq!(n["vram_total_gb"], 24.0);
        assert_eq!(n["temp_c"], 55.0);
        let rocm = json!({"card0": {"Card Series": "Radeon RX 7900 XTX", "Card Vendor": "AMD"}});
        assert_eq!(parse_rocm_name(&rocm).as_deref(), Some("Radeon RX 7900 XTX"));
        let io = r#""PerformanceStatistics" = {"In use system memory"=6442450944,"Device Utilization %"=42,"Renderer Utilization %"=40}"#;
        let (u, used) = parse_ioreg(io);
        assert_eq!(u, Some(42.0));
        assert_eq!(used, Some(6.0));
        assert_eq!(apple_gpu_gb(32.0, None), 21.33);
        assert_eq!(apple_gpu_gb(64.0, None), 48.0);
        assert_eq!(apple_gpu_gb(64.0, Some(57344.0)), 56.0);
    }

    #[test]
    fn a_k80_counts_both_of_its_gpus() {
        let k = parse_nvidia_all("Tesla K80, 100, 11441, 40, 45, 60.0, 149.00\nTesla K80, 200, 11441, 0, 52, 30.0, 149.00\n");
        assert_eq!(k["name"], "2× Tesla K80");
        assert_eq!(k["gpus"], 2);
        assert!((k["vram_total_gb"].as_f64().unwrap() - 22.35).abs() < 0.02);
        assert_eq!(k["temp_c"].as_f64(), Some(52.0));
        assert_eq!(k["util_pct"].as_f64(), Some(20.0));
        let one = parse_nvidia_all("NVIDIA GeForce RTX 3090, 1024, 24576, 37, 55, 120.5, 350.00\n");
        assert_eq!(one["name"], "NVIDIA GeForce RTX 3090");
        assert!(one.get("gpus").is_none());
    }
}
