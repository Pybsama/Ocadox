//! Images and video, made and understood locally.
//!
//! Making them: Ocadox runs stable-diffusion.cpp (`sd-cli`), which it downloads
//! with the model files into ~/.ocadox/media. Two settings for each: fast (for
//! agents making assets during tasks) and quality (for marketing). Every model
//! here is licensed for commercial use (Apache 2.0). Before generating, Ocadox
//! unloads the language models: the two don't share 24 GB.
//!
//! Understanding them: `see` sends an image, or frames sampled from a video
//! (with ffmpeg), to a vision model.

use crate::engine::Engine;
use crate::run::Run;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaSpec {
    /// Where the program and model files go. Empty: ~/.ocadox/media.
    pub dir: String,
    /// Path to your own sd-cli, instead of the one Ocadox downloads.
    pub bin: String,
    /// Which setting agents use when they don't say: "fast" or "quality".
    pub image_quality: String,
    pub video_quality: String,
    /// Longest a single image or video may take.
    pub timeout_secs: u64,
}

impl Default for MediaSpec {
    fn default() -> Self {
        Self { dir: String::new(), bin: String::new(), image_quality: "fast".into(), video_quality: "fast".into(), timeout_secs: 1800 }
    }
}

pub struct File {
    /// The sd-cli option it's passed with.
    pub flag: &'static str,
    pub repo: &'static str,
    pub path: &'static str,
    pub gb: f64,
}

impl File {
    pub fn name(&self) -> &'static str {
        self.path.rsplit('/').next().unwrap_or(self.path)
    }
    pub fn url(&self) -> String {
        format!("https://huggingface.co/{}/resolve/main/{}", self.repo, self.path)
    }
}

pub struct Preset {
    pub id: &'static str,
    pub kind: &'static str,
    pub quality: &'static str,
    pub label: &'static str,
    pub files: &'static [File],
    pub args: &'static [&'static str],
    pub width: u32,
    pub height: u32,
    /// Video frames per second the model makes.
    pub fps: u32,
}

const UMT5: File = File { flag: "--t5xxl", repo: "city96/umt5-xxl-encoder-gguf", path: "umt5-xxl-encoder-Q8_0.gguf", gb: 6.0 };

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "fast-image",
        kind: "image",
        quality: "fast",
        label: "Fast images: Flux.1 schnell, 4 steps, a few seconds each",
        files: &[
            File { flag: "--diffusion-model", repo: "second-state/FLUX.1-schnell-GGUF", path: "flux1-schnell-Q8_0.gguf", gb: 12.7 },
            File { flag: "--vae", repo: "second-state/FLUX.1-schnell-GGUF", path: "ae.safetensors", gb: 0.34 },
            File { flag: "--clip_l", repo: "second-state/FLUX.1-schnell-GGUF", path: "clip_l.safetensors", gb: 0.25 },
            File { flag: "--t5xxl", repo: "second-state/FLUX.1-schnell-GGUF", path: "t5xxl-Q8_0.gguf", gb: 5.1 },
        ],
        args: &["--cfg-scale", "1.0", "--sampling-method", "euler", "--steps", "4", "--clip-on-cpu"],
        width: 1024,
        height: 1024,
        fps: 0,
    },
    Preset {
        id: "quality-image",
        kind: "image",
        quality: "quality",
        label: "Quality images: Qwen-Image, good with text in the picture; slower",
        files: &[
            File { flag: "--diffusion-model", repo: "QuantStack/Qwen-Image-GGUF", path: "Qwen_Image-Q6_K.gguf", gb: 16.8 },
            File { flag: "--vae", repo: "Comfy-Org/Qwen-Image_ComfyUI", path: "split_files/vae/qwen_image_vae.safetensors", gb: 0.25 },
            File { flag: "--llm", repo: "mradermacher/Qwen2.5-VL-7B-Instruct-GGUF", path: "Qwen2.5-VL-7B-Instruct.Q8_0.gguf", gb: 8.1 },
        ],
        args: &["--cfg-scale", "2.5", "--sampling-method", "euler", "--steps", "30", "--offload-to-cpu", "--diffusion-fa", "--flow-shift", "3"],
        width: 1024,
        height: 1024,
        fps: 0,
    },
    Preset {
        id: "fast-video",
        kind: "video",
        quality: "fast",
        label: "Fast video: Wan 2.1 1.3B, short 480p clips",
        files: &[
            File { flag: "--diffusion-model", repo: "Comfy-Org/Wan_2.1_ComfyUI_repackaged", path: "split_files/diffusion_models/wan2.1_t2v_1.3B_fp16.safetensors", gb: 2.84 },
            File { flag: "--vae", repo: "Comfy-Org/Wan_2.1_ComfyUI_repackaged", path: "split_files/vae/wan_2.1_vae.safetensors", gb: 0.25 },
            UMT5,
        ],
        args: &["-M", "vid_gen", "--cfg-scale", "6.0", "--sampling-method", "euler", "--diffusion-fa", "--flow-shift", "3.0"],
        width: 832,
        height: 480,
        fps: 16,
    },
    Preset {
        id: "quality-video",
        kind: "video",
        quality: "quality",
        label: "Quality video: Wan 2.2 5B, 720p; several minutes per clip",
        files: &[
            File { flag: "--diffusion-model", repo: "Comfy-Org/Wan_2.2_ComfyUI_Repackaged", path: "split_files/diffusion_models/wan2.2_ti2v_5B_fp16.safetensors", gb: 10.0 },
            File { flag: "--vae", repo: "Comfy-Org/Wan_2.2_ComfyUI_Repackaged", path: "split_files/vae/wan2.2_vae.safetensors", gb: 1.4 },
            UMT5,
        ],
        args: &["-M", "vid_gen", "--cfg-scale", "6.0", "--sampling-method", "euler", "--diffusion-fa", "--offload-to-cpu", "--flow-shift", "3.0"],
        width: 1280,
        height: 704,
        fps: 24,
    },
    // For a Tesla K80 (the VPS setup builds sd-cli for it): fits one of its
    // 12 GB GPUs, text encoders on the processor, no flash attention (Kepler
    // has none). Picked over the others whenever the GPU is a Kepler.
    Preset {
        id: "k80-image",
        kind: "image",
        quality: "k80",
        label: "K80 images: Flux.1 schnell (smaller), 4 steps; minutes each",
        files: &[
            File { flag: "--diffusion-model", repo: "second-state/FLUX.1-schnell-GGUF", path: "flux1-schnell-Q4_0.gguf", gb: 6.8 },
            File { flag: "--vae", repo: "second-state/FLUX.1-schnell-GGUF", path: "ae.safetensors", gb: 0.34 },
            File { flag: "--clip_l", repo: "second-state/FLUX.1-schnell-GGUF", path: "clip_l.safetensors", gb: 0.25 },
            File { flag: "--t5xxl", repo: "second-state/FLUX.1-schnell-GGUF", path: "t5xxl-Q8_0.gguf", gb: 5.1 },
        ],
        args: &["--cfg-scale", "1.0", "--sampling-method", "euler", "--steps", "4", "--clip-on-cpu", "--vae-tiling"],
        width: 768,
        height: 768,
        fps: 0,
    },
    Preset {
        id: "k80-video",
        kind: "video",
        quality: "k80",
        label: "K80 video: Wan 2.1 1.3B, short 480p clips; an hour or more each",
        files: &[
            File { flag: "--diffusion-model", repo: "Comfy-Org/Wan_2.1_ComfyUI_repackaged", path: "split_files/diffusion_models/wan2.1_t2v_1.3B_fp16.safetensors", gb: 2.84 },
            File { flag: "--vae", repo: "Comfy-Org/Wan_2.1_ComfyUI_repackaged", path: "split_files/vae/wan_2.1_vae.safetensors", gb: 0.25 },
            UMT5,
        ],
        args: &["-M", "vid_gen", "--cfg-scale", "6.0", "--sampling-method", "euler", "--clip-on-cpu", "--vae-tiling", "--flow-shift", "3.0"],
        width: 832,
        height: 480,
        fps: 16,
    },
];

const VIDEO_NEGATIVE: &str = "blurry, low quality, distorted, deformed, static, still frame, watermark, subtitles, text artifacts, jpeg artifacts, ugly";

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

pub fn dir(engine: &Engine) -> PathBuf {
    let d = engine.cfg.read().unwrap().media.dir.clone();
    if !d.is_empty() {
        return PathBuf::from(d);
    }
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_else(|_| ".".into());
    Path::new(&home).join(".ocadox").join("media")
}

fn exe() -> &'static str {
    if cfg!(windows) {
        "sd-cli.exe"
    } else {
        "sd-cli"
    }
}

/// The sd-cli to run: yours if set, else the downloaded one.
pub fn bin(engine: &Engine) -> Option<PathBuf> {
    let own = engine.cfg.read().unwrap().media.bin.clone();
    if !own.is_empty() {
        return Path::new(&own).is_file().then(|| PathBuf::from(own));
    }
    find_file(&dir(engine).join("bin"), exe())
}

fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).ok()?.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().and_then(|n| n.to_str()) == Some(name) {
                return Some(p);
            }
        }
    }
    None
}

fn model_path(engine: &Engine, f: &File) -> PathBuf {
    dir(engine).join("models").join(f.name())
}

pub fn installed(engine: &Engine, p: &Preset) -> bool {
    bin(engine).is_some() && p.files.iter().all(|f| std::fs::metadata(model_path(engine, f)).map(|m| m.len() > 0).unwrap_or(false))
}

/// Is any setting of this kind (image, video) ready to use?
pub fn ready(engine: &Engine, kind: &str) -> bool {
    PRESETS.iter().any(|p| p.kind == kind && installed(engine, p))
}

/// What's set up, for the app and `ocadox media`.
pub fn status(engine: &Engine) -> Value {
    let cfg = engine.cfg.read().unwrap().media.clone();
    json!({
        "dir": dir(engine),
        "program": bin(engine),
        "image_quality": cfg.image_quality,
        "video_quality": cfg.video_quality,
        // The K80 settings only where there's a K80.
        "presets": PRESETS.iter().filter(|p| p.quality != "k80" || on_kepler(engine)).map(|p| {
            let missing: f64 = p.files.iter().filter(|f| !model_path(engine, f).is_file()).map(|f| f.gb).sum();
            json!({"id": p.id, "kind": p.kind, "quality": p.quality, "label": p.label, "installed": installed(engine, p),
                   "gb": p.files.iter().map(|f| f.gb).sum::<f64>(), "to_download_gb": (missing * 10.0).round() / 10.0})
        }).collect::<Vec<_>>(),
        "ffmpeg": which("ffmpeg"),
    })
}

fn which(cmd: &str) -> bool {
    crate::proc::which(cmd).is_some()
}

/// The release files for this machine: CUDA on Windows with an NVIDIA card,
/// Vulkan elsewhere on Windows and Linux, Apple Silicon on macOS.
pub fn pick_assets(names: &[String], os: &str, nvidia: bool) -> Vec<String> {
    let find = |all: &[&str]| names.iter().find(|n| all.iter().all(|a| n.contains(a))).cloned();
    match os {
        "windows" if nvidia => [find(&["bin-win-cuda12-x64"]), find(&["cudart", "win"])].into_iter().flatten().collect(),
        "windows" => find(&["bin-win-vulkan-x64"]).into_iter().collect(),
        "linux" => find(&["Linux", "x86_64-vulkan"]).or_else(|| find(&["Linux", "x86_64.zip"])).into_iter().collect(),
        "macos" => find(&["Darwin", "arm64"]).into_iter().collect(),
        _ => vec![],
    }
}

/// Download sd-cli and the files for the given settings ("fast-image", ...).
/// Files already there are kept; progress goes out as "media" events.
pub async fn setup(engine: &Arc<Engine>, ids: &[String]) -> Result<Value> {
    if engine.offline.load(std::sync::atomic::Ordering::SeqCst) {
        bail!("Offline mode is on. Turn it off to download the image and video models, then turn it back on.");
    }
    let presets: Vec<&Preset> = ids.iter().map(|id| preset(id).ok_or_else(|| anyhow!("There's no setting called {id}. Pick from: {}.", PRESETS.iter().map(|p| p.id).collect::<Vec<_>>().join(", ")))).collect::<Result<_>>()?;
    let root = dir(engine);
    std::fs::create_dir_all(root.join("models")).with_context(|| format!("Couldn't create {}", root.display()))?;
    let http = reqwest::Client::builder().user_agent("ocadox").build()?;
    if bin(engine).is_none() {
        install_program(engine, &http, &root).await?;
    }
    let mut seen = std::collections::HashSet::new();
    for f in presets.iter().flat_map(|p| p.files.iter()) {
        if seen.insert(f.name()) && !model_path(engine, f).is_file() {
            download(engine, &http, &f.url(), &model_path(engine, f), f.name()).await?;
        }
    }
    engine.bus.emit(json!({"type": "media", "state": "ready"}));
    Ok(status(engine))
}

async fn install_program(engine: &Engine, http: &reqwest::Client, root: &Path) -> Result<()> {
    let api = "https://api.github.com/repos/leejet/stable-diffusion.cpp/releases/latest";
    crate::net::record(api, "image and video program download");
    let rel: Value = http.get(api).send().await.context("Couldn't reach GitHub for stable-diffusion.cpp")?.json().await?;
    let names: Vec<String> = rel["assets"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str().map(String::from)).collect();
    let os = if cfg!(windows) { "windows" } else if cfg!(target_os = "macos") { "macos" } else { "linux" };
    let nvidia = crate::hw::gpu::detect() == crate::hw::gpu::Vendor::Nvidia;
    let pick = pick_assets(&names, os, nvidia);
    if pick.is_empty() {
        bail!("stable-diffusion.cpp has no ready-made build for this computer. Build it yourself and set media.bin to its sd-cli.");
    }
    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    for name in pick {
        let url = rel["assets"].as_array().into_iter().flatten().find(|a| a["name"] == name.as_str()).and_then(|a| a["browser_download_url"].as_str()).unwrap_or_default().to_string();
        let zip = root.join(&name);
        download(engine, http, &url, &zip, &name).await?;
        unzip(&zip, &bin_dir)?;
        let _ = std::fs::remove_file(&zip);
    }
    let Some(b) = find_file(&bin_dir, exe()) else { bail!("The download didn't contain {}.", exe()) };
    make_runnable(b.parent().unwrap_or(&bin_dir))
}

/// Zip files don't keep the "can run" bit on macOS and Linux, so set it on
/// everything next to the program (it loads libraries from there too).
/// Windows needs nothing.
fn make_runnable(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for e in std::fs::read_dir(dir)?.flatten() {
            let _ = std::fs::set_permissions(e.path(), std::fs::Permissions::from_mode(0o755));
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn unzip(zip: &Path, to: &Path) -> Result<()> {
    let mut a = zip::ZipArchive::new(std::fs::File::open(zip)?)?;
    for i in 0..a.len() {
        let mut f = a.by_index(i)?;
        let Some(rel) = f.enclosed_name() else { continue };
        let out = to.join(rel);
        if f.is_dir() {
            std::fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::io::copy(&mut f, &mut std::fs::File::create(&out)?)?;
    }
    Ok(())
}

pub(crate) async fn download(engine: &Engine, http: &reqwest::Client, url: &str, to: &Path, label: &str) -> Result<()> {
    use futures_util::StreamExt;
    use std::io::Write;
    crate::net::record(url, "image and video model download");
    let resp = http.get(url).send().await.with_context(|| format!("Couldn't download {label}"))?;
    if !resp.status().is_success() {
        bail!("Couldn't download {label}: the server answered {}.", resp.status());
    }
    let total = resp.content_length().unwrap_or(0);
    let part = to.with_extension("part");
    let mut out = std::fs::File::create(&part).with_context(|| format!("Couldn't write {}", part.display()))?;
    let (mut done, mut shown) = (0u64, 0u64);
    let mut body = resp.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.with_context(|| format!("The download of {label} was cut off. Run setup again; finished files are kept."))?;
        out.write_all(&chunk)?;
        done += chunk.len() as u64;
        if done - shown > 64 << 20 || done == total {
            shown = done;
            engine.bus.emit(json!({"type": "media", "state": "download", "file": label, "done": done, "total": total}));
        }
    }
    out.flush()?;
    drop(out);
    std::fs::rename(&part, to)?;
    Ok(())
}

/// What to make: from an agent's tool call or `ocadox media`.
#[derive(Debug, Clone, Default)]
pub struct Ask {
    pub prompt: String,
    pub quality: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub seconds: Option<f64>,
    pub seed: Option<i64>,
}

/// The extensions sd-cli can write.
pub fn check_ext(kind: &str, path: &str) -> Result<()> {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let ok: &[&str] = if kind == "image" { &["png", "jpg", "jpeg", "webp"] } else { &["webm", "webp", "avi"] };
    if ok.contains(&ext.as_str()) {
        return Ok(());
    }
    bail!(if kind == "image" { "Save images as .png, .jpg or .webp." } else { "Save videos as .webm (plays in browsers and most engines), .webp or .avi. .mp4 isn't available." })
}

/// The sd-cli command line for a request (everything after the program).
pub fn command(engine: &Engine, p: &Preset, ask: &Ask, out: &Path) -> Vec<String> {
    let mut a: Vec<String> = p.args.iter().map(|s| s.to_string()).collect();
    for f in p.files {
        a.push(f.flag.into());
        a.push(model_path(engine, f).to_string_lossy().into_owned());
    }
    // Sizes the models handle best: multiples of 16.
    let (w, h) = (ask.width.unwrap_or(p.width).clamp(256, 2048) / 16 * 16, ask.height.unwrap_or(p.height).clamp(256, 2048) / 16 * 16);
    a.extend(["-W".into(), w.to_string(), "-H".into(), h.to_string(), "-p".into(), ask.prompt.clone(), "-o".into(), out.to_string_lossy().into_owned()]);
    if p.kind == "video" {
        // Wan makes 4n+1 frames.
        let secs = ask.seconds.unwrap_or(2.0).clamp(1.0, 10.0);
        let frames = ((secs * p.fps as f64) as u32 / 4) * 4 + 1;
        a.extend(["--video-frames".into(), frames.to_string(), "-n".into(), VIDEO_NEGATIVE.into()]);
    }
    if let Some(s) = ask.seed {
        a.extend(["--seed".into(), s.to_string()]);
    }
    a
}

/// A Tesla K80 or another Kepler card: only the K80 settings run well there.
pub fn on_kepler(engine: &Engine) -> bool {
    crate::cluster::kepler(engine.monitor.last()["gpu"]["name"].as_str().unwrap_or(""))
}

/// One image, video or audio job at a time; they need the whole GPU.
pub(crate) fn gpu_lock() -> &'static tokio::sync::Mutex<()> {
    static L: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Clear the GPU for a generator: let go of the calling agent's model and
/// unload every language model. `give_back` takes the caller's model again.
pub(crate) async fn clear_gpu(engine: &Engine, caller: Option<&str>) {
    if let Some(c) = caller {
        engine.scheduler.release(c);
    }
    for id in engine.scheduler.resident().keys().cloned().collect::<Vec<_>>() {
        let _ = engine.scheduler.unload(&id).await;
    }
}

pub(crate) async fn give_back(engine: &Engine, caller: Option<&str>) {
    // The models you keep loaded come back too.
    crate::keep::rewarm(engine);
    if let Some(c) = caller {
        let _ = engine.scheduler.acquire(c, None).await;
    }
}

/// Make an image or video at `out` (an absolute path). `caller` is the model of
/// the agent asking: it's let go of so the GPU can be cleared, then taken back.
pub async fn make(engine: &Engine, run_id: &str, caller: Option<&str>, kind: &str, ask: &Ask, out: &Path) -> Result<String> {
    let want = ask.quality.clone().unwrap_or_else(|| {
        let m = engine.cfg.read().unwrap().media.clone();
        if kind == "image" { m.image_quality } else { m.video_quality }
    });
    let k80 = on_kepler(engine);
    let want = if k80 { "k80".to_string() } else { want };
    // Off a K80, its settings are just slower versions of the others.
    let p = PRESETS
        .iter()
        .find(|p| p.kind == kind && p.quality == want && installed(engine, p))
        .or_else(|| PRESETS.iter().find(|p| p.kind == kind && (k80 || p.quality != "k80") && installed(engine, p)));
    let Some(p) = p else {
        bail!("{} models aren't set up. Set them up in Improve > Images and video, or run `ocadox media setup`.", if kind == "image" { "Image" } else { "Video" })
    };
    let Some(program) = bin(engine) else { bail!("The image and video program isn't installed. Run `ocadox media setup`.") };
    check_ext(kind, &out.to_string_lossy())?;
    let _gpu = gpu_lock().lock().await;
    engine.bus.emit(json!({"type": "media", "state": "making", "runId": run_id, "kind": kind, "preset": p.id, "prompt": ask.prompt}));

    // Clear the GPU: language models out (the caller's too, for now).
    clear_gpu(engine, caller).await;
    let tmp = dir(engine).join("out");
    std::fs::create_dir_all(&tmp)?;
    let ext = out.extension().and_then(|e| e.to_str()).unwrap_or(if kind == "image" { "png" } else { "webm" }).to_lowercase();
    let made = tmp.join(format!("{}-{:06x}.{ext}", kind, rand::random::<u32>() & 0xff_ffff));
    let args = command(engine, p, ask, &made);
    let started = std::time::Instant::now();
    let mut timeout = engine.cfg.read().unwrap().media.timeout_secs;
    if k80 {
        // A K80 is slow: up to 90 minutes an image, 8 hours a video.
        timeout = timeout.max(if kind == "video" { 8 * 3600 } else { 5400 });
    }
    let mut argv: Vec<&str> = vec![program.to_str().unwrap_or("sd-cli")];
    argv.extend(args.iter().map(String::as_str));
    // Long jobs say they're still going, every few minutes.
    let ticking = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    {
        let (bus, ticking, run_id, kind) = (engine.bus.clone(), ticking.clone(), run_id.to_string(), kind.to_string());
        tokio::spawn(async move {
            let mut mins = 0;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                if !ticking.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                mins += 5;
                bus.emit(json!({"type": "media", "state": "working", "runId": run_id, "kind": kind, "minutes": mins}));
            }
        });
    }
    let r = crate::proc::run_str(&argv, Some(&tmp.to_string_lossy()), timeout).await;
    ticking.store(false, std::sync::atomic::Ordering::SeqCst);
    give_back(engine, caller).await;
    if r.code != 0 || !made.is_file() {
        let tail: String = r.err.lines().chain(r.out.lines()).filter(|l| !l.trim().is_empty()).rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        bail!("Making the {kind} failed ({}).\n{tail}", if r.timed_out { "it took too long".to_string() } else { format!("exit {}", r.code) });
    }
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(&made, out).with_context(|| format!("Couldn't save it to {}", out.display()))?;
    let _ = std::fs::remove_file(&made);
    let secs = started.elapsed().as_secs();
    engine.bus.emit(json!({"type": "media", "state": "made", "runId": run_id, "kind": kind, "preset": p.id, "path": out, "seconds": secs}));
    Ok(format!("Made {} with {} in {secs}s.", out.display(), p.label.split(':').next().unwrap_or(p.id)))
}

const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp"];
const VIDEO_EXT: &[&str] = &["mp4", "webm", "mov", "mkv", "avi", "m4v"];

/// Frames sampled evenly from a video, as PNG bytes (needs ffmpeg).
async fn frames(path: &Path, count: u32) -> Result<Vec<Vec<u8>>> {
    if !which("ffmpeg") {
        bail!("To watch videos Ocadox needs ffmpeg. Install it (Windows: winget install Gyan.FFmpeg; macOS: brew install ffmpeg; Linux: your package manager), then try again.");
    }
    let p = path.to_string_lossy().to_string();
    let probe = crate::proc::run_str(&["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", &p], None, 60).await;
    let dur: f64 = probe.out.trim().parse().unwrap_or(0.0);
    let dir = std::env::temp_dir().join(format!("ocadox-frames-{:08x}", rand::random::<u32>()));
    std::fs::create_dir_all(&dir)?;
    let rate = if dur > 0.0 { format!("fps={}/{:.3},", count, dur.max(0.1)) } else { String::new() };
    let vf = format!("{rate}scale='min(768,iw)':-2");
    let pattern = dir.join("f%02d.png").to_string_lossy().to_string();
    let r = crate::proc::run_str(&["ffmpeg", "-v", "error", "-i", &p, "-vf", &vf, "-frames:v", &count.to_string(), &pattern], None, 120).await;
    let mut out = vec![];
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)?.flatten().map(|e| e.path()).collect();
    files.sort();
    for f in files {
        out.push(std::fs::read(&f)?);
    }
    let _ = std::fs::remove_dir_all(&dir);
    if out.is_empty() {
        bail!("Couldn't read frames from {}: {}", path.display(), r.err.trim());
    }
    Ok(out)
}

/// Look at an image or video in the project and answer a question about it,
/// with a vision model.
pub async fn see(engine: &Engine, run: &Arc<Run>, caller: Option<&str>, path: &Path, question: &str) -> Result<String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let (images, what): (Vec<(String, Vec<u8>)>, String) = if IMAGE_EXT.contains(&ext.as_str()) {
        let bytes = std::fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
        if bytes.len() > 20 << 20 {
            bail!("{} is over 20 MB; make a smaller copy first.", path.display());
        }
        let mime = match ext.as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "bmp" => "image/bmp",
            _ => "image/png",
        };
        (vec![(mime.into(), bytes)], "an image".into())
    } else if VIDEO_EXT.contains(&ext.as_str()) {
        let f = frames(path, 6).await?;
        let n = f.len();
        (f.into_iter().map(|b| ("image/png".to_string(), b)).collect(), format!("{n} frames taken evenly from a video, in order"))
    } else {
        bail!("see works on images ({}) and videos ({}).", IMAGE_EXT.join(", "), VIDEO_EXT.join(", "));
    };
    let route = engine.router.route_with("vision", &run.pins)?;
    let model = engine.model(&route.model)?;
    if !model.vision {
        bail!("No vision model is available. Turn one on (Models page) to look at images and videos.");
    }
    let mut parts = vec![json!({"type": "text", "text": format!("Below is {what} ({}). {question}\nAnswer directly and concretely, in under 200 words.", path.file_name().and_then(|n| n.to_str()).unwrap_or(""))})];
    for (mime, b) in &images {
        parts.push(json!({"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(b))}}));
    }
    let msgs = vec![json!({"role": "system", "content": "[[ocadox:see]] You look at images and videos for a team of coding models and say exactly what you see."}), json!({"role": "user", "content": parts})];
    let same = caller == Some(route.model.as_str());
    if let (Some(c), false) = (caller, same) {
        engine.scheduler.release(c);
    }
    let r = async {
        if !same {
            engine.scheduler.acquire(&route.model, route.adapter.as_deref()).await?;
        }
        let r = engine.chat_streaming(&model, &msgs, None, &run.id, "see").await;
        if !same {
            engine.scheduler.release(&route.model);
        }
        r
    }
    .await;
    if let (Some(c), false) = (caller, same) {
        engine.scheduler.acquire(c, None).await?;
    }
    let text = r?.text;
    let text = regex::Regex::new(r"(?s)<think>.*?</think>").map(|re| re.replace_all(&text, "").trim().to_string()).unwrap_or(text);
    Ok(format!("{} looked at {}:\n{text}", route.model, path.file_name().and_then(|n| n.to_str()).unwrap_or("it")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_right_build() {
        let names: Vec<String> = [
            "cudart-sd-bin-win-cu12-x64.zip",
            "sd-master-cc515a0-bin-Darwin-macOS-26.6.2-arm64.zip",
            "sd-master-cc515a0-bin-Linux-Ubuntu-24.04-x86_64-vulkan.zip",
            "sd-master-cc515a0-bin-Linux-Ubuntu-24.04-x86_64.zip",
            "sd-master-cc515a0-bin-win-cpu-x64.zip",
            "sd-master-cc515a0-bin-win-cuda12-x64.zip",
            "sd-master-cc515a0-bin-win-vulkan-x64.zip",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(pick_assets(&names, "windows", true), vec!["sd-master-cc515a0-bin-win-cuda12-x64.zip", "cudart-sd-bin-win-cu12-x64.zip"]);
        assert_eq!(pick_assets(&names, "windows", false), vec!["sd-master-cc515a0-bin-win-vulkan-x64.zip"]);
        assert_eq!(pick_assets(&names, "linux", true), vec!["sd-master-cc515a0-bin-Linux-Ubuntu-24.04-x86_64-vulkan.zip"]);
        assert_eq!(pick_assets(&names, "macos", false), vec!["sd-master-cc515a0-bin-Darwin-macOS-26.6.2-arm64.zip"]);
    }

    #[test]
    fn every_setting_uses_a_known_open_file() {
        for p in PRESETS {
            assert!(!p.files.is_empty() && p.files.iter().any(|f| f.flag == "--diffusion-model"), "{}", p.id);
            for f in p.files {
                assert!(f.url().starts_with("https://huggingface.co/") && f.url().contains("/resolve/main/"), "{}", f.url());
            }
        }
        assert_eq!(PRESETS.iter().map(|p| p.id).collect::<Vec<_>>(), vec!["fast-image", "quality-image", "fast-video", "quality-video", "k80-image", "k80-video"]);
        // A K80's settings have no flash attention (Kepler can't) and keep the text encoders on the processor.
        for p in PRESETS.iter().filter(|p| p.quality == "k80") {
            assert!(!p.args.contains(&"--diffusion-fa") && p.args.contains(&"--clip-on-cpu"), "{}", p.id);
            assert!(p.files.iter().find(|f| f.flag == "--diffusion-model").map(|f| f.gb < 11.0).unwrap_or(false), "{} must fit one 12 GB K80 GPU", p.id);
        }
    }

    #[test]
    fn output_formats() {
        assert!(check_ext("image", "art/coin.png").is_ok());
        assert!(check_ext("video", "trailer.webm").is_ok());
        let e = check_ext("video", "trailer.mp4").unwrap_err().to_string();
        assert!(e.contains(".webm"), "{e}");
    }
}
