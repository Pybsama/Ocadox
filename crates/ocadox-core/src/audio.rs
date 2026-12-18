//! Audio, made locally: voices (Qwen3-TTS: design a voice from a description,
//! clone one from a short sample, or use a built-in one), music and songs
//! (ACE-Step 1.5) and game sound effects (a synthesizer, sfx.rs). All
//! Apache 2.0 or MIT, so what you make can be used commercially.
//!
//! The brain routes it like other work: for each job it picks the engine that
//! fits and is set up, says why in the activity, and records whether it
//! worked. The GPU is cleared of language models first, as for images.
//!
//! Setup: Ocadox downloads uv and makes a private Python environment for the
//! voice model in ~/.ocadox/media/audio, and fetches ACE-Step there; models
//! download on first use. Nothing touches your own Python.

use crate::engine::Engine;
use crate::proc::Output;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSpec {
    /// A Python that already has qwen-tts, instead of the one Ocadox sets up.
    pub python: String,
    /// An ACE-Step API you already run (http://127.0.0.1:8001), instead of the
    /// one Ocadox starts.
    pub music_url: String,
    /// Longest a single voice line or song may take.
    pub timeout_secs: u64,
    /// kokoro.cpp's kokoro-cli, for voices on GPUs PyTorch no longer
    /// supports (a Tesla K80: the VPS setup builds it for the K80).
    pub kokoro_bin: String,
}

impl Default for AudioSpec {
    fn default() -> Self {
        Self { python: String::new(), music_url: String::new(), timeout_secs: 1800, kokoro_bin: String::new() }
    }
}

pub fn dir(engine: &Engine) -> PathBuf {
    crate::media::dir(engine).join("audio")
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.into()
    }
}

/// Run a program with extra environment variables (and no console window).
async fn run_env(argv: &[&str], cwd: Option<&Path>, env: &[(&str, String)], secs: u64) -> Output {
    let mut cmd = tokio::process::Command::new(argv[0]);
    crate::proc::no_window(&mut cmd).args(&argv[1..]).kill_on_drop(true);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    match tokio::time::timeout(Duration::from_secs(secs), cmd.output()).await {
        Ok(Ok(o)) => Output { code: o.status.code().unwrap_or(-1), out: String::from_utf8_lossy(&o.stdout).into(), err: String::from_utf8_lossy(&o.stderr).into(), ..Default::default() },
        Ok(Err(e)) => Output { code: -1, err: format!("Couldn't start {}: {e}", argv[0]), ..Default::default() },
        Err(_) => Output { code: 124, err: "timed out".into(), timed_out: true, ..Default::default() },
    }
}

fn hf_env(engine: &Engine) -> Vec<(&'static str, String)> {
    let mut env = vec![("HF_HOME", dir(engine).join("hf").to_string_lossy().into_owned())];
    // Current PyTorch has no Kepler kernels (a Tesla K80 on a VPS): run the
    // voice and music models on the processor there instead of failing.
    let gpu = engine.monitor.last()["gpu"]["name"].as_str().unwrap_or("").to_string();
    if crate::cluster::kepler(&gpu) {
        env.push(("CUDA_VISIBLE_DEVICES", String::new()));
    }
    env
}

// ---------------------------------------------------------------- what's set up

fn voice_python(engine: &Engine) -> Option<PathBuf> {
    let own = engine.cfg.read().unwrap().audio.python.clone();
    if !own.is_empty() {
        return Path::new(&own).is_file().then(|| PathBuf::from(own));
    }
    let env = dir(engine).join("voice-env");
    let p = if cfg!(windows) { env.join("Scripts").join("python.exe") } else { env.join("bin").join("python") };
    (p.is_file() && dir(engine).join("voice-env").join(".ocadox-ready").is_file()).then_some(p)
}

fn ace_dir(engine: &Engine) -> PathBuf {
    dir(engine).join("ace-step")
}

fn uv(engine: &Engine) -> Option<PathBuf> {
    let p = dir(engine).join("bin").join(exe("uv"));
    p.is_file().then_some(p).or_else(|| crate::proc::which("uv").map(PathBuf::from))
}

pub fn voice_ready(engine: &Engine) -> bool {
    voice_python(engine).is_some()
}

fn kokoro_dir(engine: &Engine) -> PathBuf {
    dir(engine).join("kokoro")
}

fn kokoro_bin(engine: &Engine) -> Option<PathBuf> {
    let b = engine.cfg.read().unwrap().audio.kokoro_bin.clone();
    (!b.is_empty() && Path::new(&b).is_file()).then(|| PathBuf::from(b))
}

pub fn kokoro_ready(engine: &Engine) -> bool {
    kokoro_bin(engine).is_some() && kokoro_dir(engine).join(KOKORO_MODEL).is_file()
}

pub fn music_ready(engine: &Engine) -> bool {
    !engine.cfg.read().unwrap().audio.music_url.is_empty() || (ace_dir(engine).join(".ocadox-ready").is_file() && uv(engine).is_some())
}

pub fn ffmpeg_ready() -> bool {
    crate::proc::which("ffmpeg").is_some()
}

pub fn status(engine: &Engine) -> Value {
    json!({"dir": dir(engine), "voice": voice_ready(engine) || kokoro_ready(engine), "music": music_ready(engine), "sound": true, "mix": ffmpeg_ready(),
           "engines": ENGINES.iter().map(|e| json!({"id": e.id, "kind": e.kind, "label": e.label, "ready": ready(engine, e.id)})).collect::<Vec<_>>()})
}

// ---------------------------------------------------------------- the brain's choice

pub struct AudioEngine {
    pub id: &'static str,
    pub kind: &'static str,
    pub label: &'static str,
    /// Starting score; real results move it.
    pub base: f64,
}

pub const ENGINES: &[AudioEngine] = &[
    AudioEngine { id: "qwen3-tts-clone", kind: "voice", label: "Qwen3-TTS, speaking in the voice of a sample clip", base: 82.0 },
    AudioEngine { id: "qwen3-tts-design", kind: "voice", label: "Qwen3-TTS, a voice designed from your description", base: 80.0 },
    AudioEngine { id: "qwen3-tts-preset", kind: "voice", label: "Qwen3-TTS, a built-in voice", base: 72.0 },
    AudioEngine { id: "kokoro", kind: "voice", label: "Kokoro 82M (kokoro.cpp), one of 54 built-in voices", base: 70.0 },
    AudioEngine { id: "ace-step", kind: "music", label: "ACE-Step 1.5, songs and instrumentals", base: 80.0 },
    AudioEngine { id: "synth", kind: "sound", label: "Sound synthesizer (no AI)", base: 80.0 },
];

fn ready(engine: &Engine, id: &str) -> bool {
    match id {
        "qwen3-tts-clone" | "qwen3-tts-design" | "qwen3-tts-preset" => voice_ready(engine),
        "ace-step" => music_ready(engine),
        "kokoro" => kokoro_ready(engine),
        _ => true,
    }
}

/// Starting score here. On a Kepler GPU (a K80) PyTorch can't use the card, so
/// Qwen3-TTS runs on the processor and Kokoro, which runs on the K80, goes first.
fn base(engine: &Engine, e: &AudioEngine) -> f64 {
    let kepler = crate::cluster::kepler(engine.monitor.last()["gpu"]["name"].as_str().unwrap_or(""));
    match (kepler, e.id) {
        (true, "kokoro") => 88.0,
        (true, id) if id.starts_with("qwen3-tts") => e.base - 15.0,
        _ => e.base,
    }
}

/// Pick the engine for a job, like the router picks a model: the ones that
/// can do this request and are set up, best score first (starting scores
/// corrected by how often each one's work came out). Says why.
pub fn route(engine: &Engine, run_id: &str, kind: &str, fits: &[&str]) -> Result<&'static AudioEngine> {
    let mut cands: Vec<(&AudioEngine, f64, String)> = ENGINES
        .iter()
        .filter(|e| e.kind == kind && fits.contains(&e.id) && ready(engine, e.id))
        .map(|e| {
            let (p, f) = engine.history.get(e.id, kind);
            let n = (p + f) as f64;
            let b = base(engine, e);
            let score = if n > 0.0 { (b / 100.0 * 4.0 + p as f64) / (4.0 + n) * 100.0 } else { b };
            (e, score, if n > 0.0 { format!("{p}/{} worked", p + f) } else { "estimate".to_string() })
        })
        .collect();
    cands.sort_by(|a, b| b.1.total_cmp(&a.1));
    let Some((best, score, note)) = cands.first() else {
        bail!(match kind {
            "voice" => "Voices aren't set up. Set them up in Improve > Images, video and audio, or run `ocadox audio setup voice`.",
            "music" => "Music isn't set up. Set it up in Improve > Images, video and audio, or run `ocadox audio setup music`.",
            _ => "Nothing is set up to make that.",
        })
    };
    engine.bus.emit(json!({"type": "route", "runId": run_id, "stepId": kind, "kind": kind, "model": best.id,
        "reason": format!("{} ({:.0}, {note})", best.label, score), "candidates": cands.iter().map(|c| json!({"model": c.0.id, "score": c.1})).collect::<Vec<_>>()}));
    Ok(best)
}

// ---------------------------------------------------------------- setup

async fn install_uv(engine: &Engine, http: &reqwest::Client) -> Result<PathBuf> {
    if let Some(u) = uv(engine) {
        return Ok(u);
    }
    let asset = if cfg!(windows) {
        "uv-x86_64-pc-windows-msvc.zip"
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") { "uv-aarch64-apple-darwin.tar.gz" } else { "uv-x86_64-apple-darwin.tar.gz" }
    } else {
        "uv-x86_64-unknown-linux-gnu.tar.gz"
    };
    let url = format!("https://github.com/astral-sh/uv/releases/latest/download/{asset}");
    crate::net::record(&url, "audio setup (uv)");
    let bytes = http.get(&url).send().await.context("Couldn't reach GitHub to download uv")?.error_for_status()?.bytes().await?;
    let bin = dir(engine).join("bin");
    std::fs::create_dir_all(&bin)?;
    let want = exe("uv");
    if asset.ends_with(".zip") {
        let mut a = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
        for i in 0..a.len() {
            let mut f = a.by_index(i)?;
            if f.name().rsplit('/').next() == Some(want.as_str()) {
                std::io::copy(&mut f, &mut std::fs::File::create(bin.join(&want))?)?;
            }
        }
    } else {
        let mut a = tar::Archive::new(flate2::read::GzDecoder::new(std::io::Cursor::new(bytes)));
        for e in a.entries()? {
            let mut e = e?;
            if e.path()?.file_name().and_then(|n| n.to_str()) == Some(want.as_str()) {
                e.unpack(bin.join(&want))?;
            }
        }
    }
    let p = bin.join(&want);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
    }
    p.is_file().then_some(p).ok_or_else(|| anyhow!("The uv download didn't contain {want}."))
}

fn step(engine: &Engine, text: &str) {
    engine.bus.emit(json!({"type": "media", "state": "setup", "text": text}));
}

fn fail(what: &str, o: &Output) -> anyhow::Error {
    let tail: Vec<&str> = o.err.lines().chain(o.out.lines()).filter(|l| !l.trim().is_empty()).collect();
    anyhow!("{what} failed:\n{}", tail[tail.len().saturating_sub(8)..].join("\n"))
}

/// Set up "voice" and/or "music". Takes a while: several GB of downloads.
pub async fn setup(engine: &Engine, which: &[String]) -> Result<Value> {
    if engine.offline.load(std::sync::atomic::Ordering::SeqCst) {
        bail!("Offline mode is on. Turn it off to download the audio models, then turn it back on.");
    }
    let root = dir(engine);
    std::fs::create_dir_all(&root)?;
    let http = reqwest::Client::builder().user_agent("ocadox").build()?;
    let uvs = if which.iter().any(|w| w == "voice" || w == "music") {
        step(engine, "Getting uv (it manages the audio models' Python)...");
        install_uv(engine, &http).await?.to_string_lossy().to_string()
    } else {
        String::new()
    };
    let env = hf_env(engine);
    let nvidia = crate::hw::gpu::detect() == crate::hw::gpu::Vendor::Nvidia;
    for w in which {
        match w.as_str() {
            "voice" => {
                let venv = root.join("voice-env");
                step(engine, "Making the voice model's Python environment...");
                let o = run_env(&[&uvs, "venv", "--python", "3.12", &venv.to_string_lossy()], Some(&root), &env, 900).await;
                if o.code != 0 {
                    return Err(fail("Making the Python environment", &o));
                }
                let py = if cfg!(windows) { venv.join("Scripts").join("python.exe") } else { venv.join("bin").join("python") };
                let pys = py.to_string_lossy().to_string();
                if nvidia && cfg!(windows) {
                    // PyPI's torch for Windows has no CUDA; this one uses your NVIDIA card.
                    step(engine, "Installing PyTorch with CUDA (about 3 GB)...");
                    let o = run_env(&[&uvs, "pip", "install", "--python", &pys, "torch", "--index-url", "https://download.pytorch.org/whl/cu128"], Some(&root), &env, 3600).await;
                    if o.code != 0 {
                        return Err(fail("Installing PyTorch", &o));
                    }
                }
                step(engine, "Installing Qwen3-TTS...");
                let o = run_env(&[&uvs, "pip", "install", "--python", &pys, "qwen-tts", "soundfile"], Some(&root), &env, 3600).await;
                if o.code != 0 {
                    return Err(fail("Installing Qwen3-TTS", &o));
                }
                std::fs::write(venv.join(".ocadox-ready"), "")?;
            }
            "music" => {
                let ace = ace_dir(engine);
                if !ace.join("pyproject.toml").is_file() {
                    step(engine, "Getting ACE-Step 1.5...");
                    let o = run_env(&["git", "clone", "--depth", "1", "https://github.com/ACE-Step/ACE-Step-1.5.git", &ace.to_string_lossy()], Some(&root), &env, 900).await;
                    if o.code != 0 {
                        return Err(fail("Downloading ACE-Step (needs git)", &o));
                    }
                }
                step(engine, "Installing ACE-Step's Python packages (several GB)...");
                let o = run_env(&[&uvs, "sync"], Some(&ace), &env, 3600).await;
                if o.code != 0 {
                    return Err(fail("Installing ACE-Step", &o));
                }
                std::fs::write(ace.join(".ocadox-ready"), "")?;
            }
            "kokoro" => {
                if kokoro_bin(engine).is_none() {
                    bail!("kokoro-cli isn't set: build kokoro.cpp and set audio.kokoro_bin to it (the K80 setup does this).");
                }
                let kd = kokoro_dir(engine);
                std::fs::create_dir_all(kd.join("voices"))?;
                step(engine, "Downloading Kokoro and its 54 voices (about 180 MB)...");
                let base_url = "https://huggingface.co/simonfxr/kokoro.cpp-GGUF/resolve/main";
                let model = kd.join(KOKORO_MODEL);
                if !model.is_file() {
                    crate::media::download(engine, &http, &format!("{base_url}/{KOKORO_MODEL}"), &model, "Kokoro").await?;
                }
                for (name, _, _) in KOKORO_VOICES {
                    let f = kd.join("voices").join(format!("kokoro-voice-{name}.gguf"));
                    if !f.is_file() {
                        crate::media::download(engine, &http, &format!("{base_url}/voices/kokoro-voice-{name}.gguf"), &f, name).await?;
                    }
                }
            }
            other => bail!("There's nothing called {other} to set up. Use voice, music or kokoro."),
        }
    }
    step(engine, "");
    engine.bus.emit(json!({"type": "media", "state": "ready"}));
    Ok(status(engine))
}

// ---------------------------------------------------------------- voices

const VOICE_RUNNER: &str = r#"import json, sys
import torch, soundfile as sf
from qwen_tts import Qwen3TTSModel
a = json.load(open(sys.argv[1], encoding="utf-8"))
ids = {"design": "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign", "clone": "Qwen/Qwen3-TTS-12Hz-1.7B-Base", "preset": "Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice"}
dev = "cuda:0" if torch.cuda.is_available() else "cpu"
m = Qwen3TTSModel.from_pretrained(ids[a["mode"]], device_map=dev, dtype=torch.bfloat16 if dev != "cpu" else torch.float32)
if a["mode"] == "design":
    wavs, sr = m.generate_voice_design(text=a["text"], language=a["language"], instruct=a["voice"])
elif a["mode"] == "clone":
    kw = dict(text=a["text"], language=a["language"], ref_audio=a["like"])
    if a.get("like_text"):
        kw["ref_text"] = a["like_text"]
    else:
        kw["x_vector_only_mode"] = True
    wavs, sr = m.generate_voice_clone(**kw)
else:
    wavs, sr = m.generate_custom_voice(text=a["text"], language=a["language"], speaker=a.get("speaker") or "Ryan", instruct=a.get("voice") or "")
sf.write(a["out"], wavs[0], sr)
print(json.dumps({"ok": True, "rate": sr}))
"#;

#[derive(Debug, Clone, Default)]
pub struct Speak {
    pub text: String,
    /// How it should sound ("gruff old dwarf, slow, amused").
    pub voice: String,
    /// A short clip to sound like.
    pub like: Option<PathBuf>,
    /// What's said in that clip (better cloning when given).
    pub like_text: String,
    pub language: String,
    pub speaker: String,
}

const KOKORO_MODEL: &str = "kokoro-82m-f16.gguf";

/// Kokoro's voices: name, language (as Ocadox's voice requests say it), and
/// the espeak-ng code that reads that language. The first letter of a name
/// is the language, the second f or m.
const KOKORO_VOICES: &[(&str, &str, &str)] = &[
    ("af_heart", "English", "en-us"), ("af_alloy", "English", "en-us"), ("af_aoede", "English", "en-us"), ("af_bella", "English", "en-us"),
    ("af_jessica", "English", "en-us"), ("af_kore", "English", "en-us"), ("af_nicole", "English", "en-us"), ("af_nova", "English", "en-us"),
    ("af_river", "English", "en-us"), ("af_sarah", "English", "en-us"), ("af_sky", "English", "en-us"), ("am_adam", "English", "en-us"),
    ("am_echo", "English", "en-us"), ("am_eric", "English", "en-us"), ("am_fenrir", "English", "en-us"), ("am_liam", "English", "en-us"),
    ("am_michael", "English", "en-us"), ("am_onyx", "English", "en-us"), ("am_puck", "English", "en-us"), ("am_santa", "English", "en-us"),
    ("bf_alice", "British", "en-gb"), ("bf_emma", "British", "en-gb"), ("bf_isabella", "British", "en-gb"), ("bf_lily", "British", "en-gb"),
    ("bm_daniel", "British", "en-gb"), ("bm_fable", "British", "en-gb"), ("bm_george", "British", "en-gb"), ("bm_lewis", "British", "en-gb"),
    ("ef_dora", "Spanish", "es"), ("em_alex", "Spanish", "es"), ("em_santa", "Spanish", "es"),
    ("ff_siwis", "French", "fr-fr"),
    ("hf_alpha", "Hindi", "hi"), ("hf_beta", "Hindi", "hi"), ("hm_omega", "Hindi", "hi"), ("hm_psi", "Hindi", "hi"),
    ("if_sara", "Italian", "it"), ("im_nicola", "Italian", "it"),
    ("jf_alpha", "Japanese", "ja"), ("jf_gongitsune", "Japanese", "ja"), ("jf_nezumi", "Japanese", "ja"), ("jf_tebukuro", "Japanese", "ja"), ("jm_kumo", "Japanese", "ja"),
    ("pf_dora", "Portuguese", "pt-br"), ("pm_alex", "Portuguese", "pt-br"), ("pm_santa", "Portuguese", "pt-br"),
    ("zf_xiaobei", "Chinese", "cmn"), ("zf_xiaoni", "Chinese", "cmn"), ("zf_xiaoxiao", "Chinese", "cmn"), ("zf_xiaoyi", "Chinese", "cmn"),
    ("zm_yunjian", "Chinese", "cmn"), ("zm_yunxi", "Chinese", "cmn"), ("zm_yunxia", "Chinese", "cmn"), ("zm_yunyang", "Chinese", "cmn"),
];

/// Which Kokoro voice says this: the one named, else one for the language,
/// a man's when the description asks for one.
fn kokoro_voice(s: &Speak) -> (&'static str, &'static str) {
    if let Some(v) = KOKORO_VOICES.iter().find(|v| v.0.eq_ignore_ascii_case(s.speaker.trim())) {
        return (v.0, v.2);
    }
    let asked = s.language.to_lowercase();
    let lang = if asked.contains("mandarin") {
        "Chinese"
    } else if asked.contains("uk") || asked.contains("england") {
        "British"
    } else {
        KOKORO_VOICES.iter().map(|v| v.1).find(|l| asked.contains(&l.to_lowercase())).unwrap_or("English")
    };
    let d = format!(" {} ", s.voice.to_lowercase().replace(|c: char| !c.is_alphanumeric(), " "));
    let male = [" man ", " male ", " boy ", " guy ", " he ", " his ", " father ", " dwarf ", " king "].iter().any(|w| d.contains(w))
        && ![" woman ", " female ", " girl ", " she ", " her "].iter().any(|w| d.contains(w));
    let of_lang: Vec<&(&str, &str, &str)> = KOKORO_VOICES.iter().filter(|v| v.1 == lang).collect();
    let pick = of_lang.iter().find(|v| (v.0.as_bytes()[1] == b'm') == male).or(of_lang.first()).copied().unwrap_or(&KOKORO_VOICES[0]);
    (pick.0, pick.2)
}

async fn speak_kokoro(engine: &Engine, run_id: &str, caller: Option<&str>, s: &Speak, out: &Path, pick: &AudioEngine) -> Result<String> {
    let bin = kokoro_bin(engine).ok_or_else(|| anyhow!("Kokoro isn't set up."))?;
    let (voice, lang) = kokoro_voice(s);
    let kd = kokoro_dir(engine);
    let work = dir(engine).join("work");
    std::fs::create_dir_all(&work)?;
    let tmp = work.join(format!("voice-{:06x}.wav", rand::random::<u32>() & 0xff_ffff));
    let _gpu = crate::media::gpu_lock().lock().await;
    engine.bus.emit(json!({"type": "media", "state": "making", "runId": run_id, "kind": "voice", "prompt": s.text.chars().take(80).collect::<String>()}));
    crate::media::clear_gpu(engine, caller).await;
    let started = std::time::Instant::now();
    let timeout = engine.cfg.read().unwrap().audio.timeout_secs;
    let (m, v, o) = (kd.join(KOKORO_MODEL), kd.join("voices").join(format!("kokoro-voice-{voice}.gguf")), tmp.to_string_lossy().to_string());
    let r = run_env(&[&bin.to_string_lossy(), "-m", &m.to_string_lossy(), "-v", &v.to_string_lossy(), "-l", lang, "-o", &o, &s.text], Some(&work), &[], timeout).await;
    crate::media::give_back(engine, caller).await;
    let ok = r.code == 0 && tmp.is_file();
    engine.history.record(pick.id, "voice", ok);
    if !ok {
        return Err(fail("Making the voice line with Kokoro", &r));
    }
    save(&tmp, out)?;
    engine.bus.emit(json!({"type": "media", "state": "made", "runId": run_id, "kind": "voice", "path": out, "seconds": started.elapsed().as_secs()}));
    Ok(format!("Saved {} (Kokoro, the {voice} voice).", out.display()))
}

pub async fn speak(engine: &Engine, run_id: &str, caller: Option<&str>, s: &Speak, out: &Path) -> Result<String> {
    if s.text.trim().is_empty() {
        bail!("Say what the voice should say (text).");
    }
    if out.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("wav")) != Some(true) {
        bail!("Voice lines are saved as .wav.");
    }
    let fits: &[&str] = if s.like.is_some() { &["qwen3-tts-clone"] } else if !s.voice.is_empty() { &["qwen3-tts-design", "qwen3-tts-preset", "kokoro"] } else { &["qwen3-tts-preset", "qwen3-tts-design", "kokoro"] };
    let pick = route(engine, run_id, "voice", fits)?;
    if pick.id == "kokoro" {
        return speak_kokoro(engine, run_id, caller, s, out, pick).await;
    }
    let py = voice_python(engine).ok_or_else(|| anyhow!("Voices aren't set up. Run `ocadox audio setup voice`."))?;
    let mode = pick.id.trim_start_matches("qwen3-tts-");
    let work = dir(engine).join("work");
    std::fs::create_dir_all(&work)?;
    let runner = work.join("voice_runner.py");
    std::fs::write(&runner, VOICE_RUNNER)?;
    let tmp = work.join(format!("voice-{:06x}.wav", rand::random::<u32>() & 0xff_ffff));
    let args = work.join(format!("voice-{:06x}.json", rand::random::<u32>() & 0xff_ffff));
    let voice = if mode == "design" && s.voice.is_empty() { "A clear, natural, friendly voice.".to_string() } else { s.voice.clone() };
    std::fs::write(&args, json!({"mode": mode, "text": s.text, "voice": voice, "like": s.like, "like_text": s.like_text,
        "language": if s.language.is_empty() { "English" } else { &s.language }, "speaker": s.speaker, "out": tmp}).to_string())?;
    let _gpu = crate::media::gpu_lock().lock().await;
    engine.bus.emit(json!({"type": "media", "state": "making", "runId": run_id, "kind": "voice", "prompt": s.text.chars().take(80).collect::<String>()}));
    crate::media::clear_gpu(engine, caller).await;
    let started = std::time::Instant::now();
    let timeout = engine.cfg.read().unwrap().audio.timeout_secs;
    let o = run_env(&[&py.to_string_lossy(), &runner.to_string_lossy(), &args.to_string_lossy()], Some(&work), &hf_env(engine), timeout).await;
    crate::media::give_back(engine, caller).await;
    let _ = std::fs::remove_file(&args);
    let ok = o.code == 0 && tmp.is_file();
    engine.history.record(pick.id, "voice", ok);
    if !ok {
        return Err(fail("Making the voice line", &o));
    }
    save(&tmp, out)?;
    engine.bus.emit(json!({"type": "media", "state": "made", "runId": run_id, "kind": "voice", "path": out, "seconds": started.elapsed().as_secs()}));
    Ok(format!("Saved {} ({}).", out.display(), pick.label))
}

fn save(tmp: &Path, out: &Path) -> Result<()> {
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::copy(tmp, out).with_context(|| format!("Couldn't save it to {}", out.display()))?;
    let _ = std::fs::remove_file(tmp);
    Ok(())
}

// ---------------------------------------------------------------- music

#[derive(Debug, Clone, Default)]
pub struct Music {
    /// Style, mood, instruments, tempo ("calm lo-fi piano, rain, 80 bpm").
    pub prompt: String,
    /// Song lyrics; empty for an instrumental.
    pub lyrics: String,
    pub seconds: u32,
    pub seed: Option<i64>,
}

/// A free port on this computer for the music server.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).unwrap_or(8001)
}

fn find_key<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key).or_else(|| o.values().find_map(|x| find_key(x, key))),
        Value::Array(a) => a.iter().find_map(|x| find_key(x, key)),
        _ => None,
    }
}

pub async fn music(engine: &Engine, run_id: &str, caller: Option<&str>, m: &Music, out: &Path) -> Result<String> {
    if m.prompt.trim().is_empty() {
        bail!("Describe the music (prompt): style, mood, instruments, tempo.");
    }
    let ext = out.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if !["mp3", "wav", "flac"].contains(&ext.as_str()) {
        bail!("Music is saved as .mp3, .wav or .flac.");
    }
    let pick = route(engine, run_id, "music", &["ace-step"])?;
    let _gpu = crate::media::gpu_lock().lock().await;
    engine.bus.emit(json!({"type": "media", "state": "making", "runId": run_id, "kind": "music", "prompt": m.prompt}));
    crate::media::clear_gpu(engine, caller).await;
    let started = std::time::Instant::now();
    let r = music_job(engine, m, &ext, out).await;
    crate::media::give_back(engine, caller).await;
    engine.history.record(pick.id, "music", r.is_ok());
    r?;
    engine.bus.emit(json!({"type": "media", "state": "made", "runId": run_id, "kind": "music", "path": out, "seconds": started.elapsed().as_secs()}));
    Ok(format!("Saved {} ({}s, {}).", out.display(), m.seconds.clamp(10, 600), pick.label))
}

async fn music_job(engine: &Engine, m: &Music, ext: &str, out: &Path) -> Result<()> {
    let (own_url, timeout) = {
        let c = engine.cfg.read().unwrap();
        (c.audio.music_url.trim_end_matches('/').to_string(), c.audio.timeout_secs)
    };
    if !own_url.is_empty() {
        // Only a music server on your own machines, like model servers.
        crate::net::model_server(&own_url, false)?;
    }
    let http = reqwest::Client::builder().timeout(Duration::from_secs(60)).build()?;
    // Use your own ACE-Step if you run one; otherwise start Ocadox's for this job.
    let mut server: Option<tokio::process::Child> = None;
    let base = if !own_url.is_empty() {
        own_url
    } else {
        let port = free_port();
        let uv = uv(engine).ok_or_else(|| anyhow!("Music isn't set up. Run `ocadox audio setup music`."))?;
        let mut cmd = tokio::process::Command::new(uv);
        crate::proc::no_window(&mut cmd).args(["run", "acestep-api"]).current_dir(ace_dir(engine)).kill_on_drop(true);
        cmd.env("ACESTEP_API_HOST", "127.0.0.1").env("ACESTEP_API_PORT", port.to_string()).env("ACESTEP_OFFLOAD_TO_CPU", "true");
        for (k, v) in hf_env(engine) {
            cmd.env(k, v);
        }
        cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        server = Some(cmd.spawn().context("Couldn't start ACE-Step")?);
        format!("http://127.0.0.1:{port}")
    };
    // Wait for it (the first start also downloads the models).
    let deadline = std::time::Instant::now() + Duration::from_secs(timeout);
    loop {
        if let Ok(r) = http.get(format!("{base}/health")).send().await {
            if r.status().is_success() {
                break;
            }
        }
        if let Some(s) = server.as_mut() {
            if let Ok(Some(code)) = s.try_wait() {
                bail!("ACE-Step stopped while starting (exit {code}). Run `ocadox audio setup music` again.");
            }
        }
        if std::time::Instant::now() > deadline {
            bail!("ACE-Step didn't start in time.");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let format = if ext == "wav" { "wav" } else { ext };
    let req = json!({"prompt": m.prompt, "lyrics": if m.lyrics.trim().is_empty() { "[Instrumental]" } else { m.lyrics.as_str() },
        "audio_duration": m.seconds.clamp(10, 600), "seed": m.seed.unwrap_or(-1), "use_random_seed": m.seed.is_none(), "audio_format": format, "batch_size": 1});
    let made: Value = http.post(format!("{base}/release_task")).json(&req).send().await?.json().await?;
    let task = find_key(&made, "task_id").and_then(|t| t.as_str().map(String::from).or_else(|| Some(t.to_string()))).ok_or_else(|| anyhow!("ACE-Step didn't take the job: {made}"))?;
    let file = loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let q: Value = http.post(format!("{base}/query_result")).json(&json!({"task_id_list": [task]})).send().await?.json().await?;
        let entry = find_key(&q, "status").map(|_| q.clone()).unwrap_or_default();
        let status = find_key(&entry, "status").and_then(Value::as_i64).unwrap_or(0);
        if status == 2 {
            bail!("ACE-Step couldn't make it: {}", find_key(&entry, "error").map(|e| e.to_string()).unwrap_or_else(|| entry.to_string()));
        }
        if status == 1 {
            // The result is a JSON string listing the files.
            let res = find_key(&entry, "result").cloned().unwrap_or_default();
            let res: Value = match res {
                Value::String(s) => serde_json::from_str(&s).unwrap_or(Value::String(s)),
                v => v,
            };
            break find_key(&res, "file").and_then(Value::as_str).map(String::from).ok_or_else(|| anyhow!("ACE-Step finished but gave no file: {res}"))?;
        }
        if std::time::Instant::now() > deadline {
            bail!("The music took longer than {timeout} seconds.");
        }
    };
    let url = if file.starts_with("http") {
        file
    } else if file.starts_with('/') && file.contains('?') {
        format!("{base}{file}")
    } else {
        let mut u = reqwest::Url::parse(&format!("{base}/v1/audio"))?;
        u.query_pairs_mut().append_pair("path", &file);
        u.to_string()
    };
    let bytes = http.get(url).send().await?.error_for_status()?.bytes().await?;
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(out, &bytes)?;
    if let Some(mut s) = server {
        let _ = s.kill().await;
    }
    Ok(())
}

// ---------------------------------------------------------------- sound effects

pub fn sound(engine: &Engine, run_id: &str, kind: &str, seed: Option<u32>, out: &Path) -> Result<String> {
    if out.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("wav")) != Some(true) {
        bail!("Sound effects are saved as .wav.");
    }
    let pick = route(engine, run_id, "sound", &["synth"])?;
    let seed = seed.unwrap_or_else(rand::random::<u32>);
    let r = crate::sfx::make(kind, seed);
    engine.history.record(pick.id, "sound", r.is_ok());
    let (wav, secs) = r?;
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(out, wav)?;
    Ok(format!("Saved {} ({kind}, {secs:.2}s, seed {seed}; the same seed makes the same sound).", out.display()))
}

// ---------------------------------------------------------------- putting sound on video

/// Put an audio track on a video (ffmpeg). `keep` mixes it with the video's
/// own sound instead of replacing it. The video is copied as it is.
pub async fn mix(video: &Path, audio: &Path, out: &Path, volume: f64, keep: bool) -> Result<String> {
    if !ffmpeg_ready() {
        bail!("Putting sound on video needs ffmpeg. Install it (Windows: winget install Gyan.FFmpeg), then try again.");
    }
    let (v, a, o) = (video.to_string_lossy().to_string(), audio.to_string_lossy().to_string(), out.to_string_lossy().to_string());
    let codec = if o.to_lowercase().ends_with(".webm") { "libopus" } else { "aac" };
    let vol = format!("volume={:.2}", volume.clamp(0.0, 4.0));
    let filter = if keep { format!("[1:a]{vol}[m];[0:a][m]amix=inputs=2:duration=first[a]") } else { format!("[1:a]{vol}[a]") };
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    let r = crate::proc::run_str(&["ffmpeg", "-v", "error", "-y", "-i", &v, "-i", &a, "-filter_complex", &filter, "-map", "0:v", "-map", "[a]", "-c:v", "copy", "-c:a", codec, "-shortest", &o], None, 600).await;
    if r.code != 0 || !out.is_file() {
        bail!("ffmpeg couldn't put the sound on: {}", r.err.trim());
    }
    Ok(format!("Saved {} with the sound{}.", out.display(), if keep { " mixed in" } else { "" }))
}

#[cfg(test)]
mod kokoro_tests {
    use super::{kokoro_voice, Speak, KOKORO_VOICES};

    fn ask(lang: &str, voice: &str, speaker: &str) -> Speak {
        Speak { text: "Hi".into(), language: lang.into(), voice: voice.into(), speaker: speaker.into(), ..Default::default() }
    }

    #[test]
    fn kokoro_picks_a_voice_for_the_language_and_the_description() {
        assert_eq!(kokoro_voice(&ask("", "", "")), ("af_heart", "en-us"));
        assert_eq!(kokoro_voice(&ask("English", "a gruff old man, slow", "")), ("am_adam", "en-us"));
        assert_eq!(kokoro_voice(&ask("English", "a calm woman", "")), ("af_heart", "en-us"));
        assert_eq!(kokoro_voice(&ask("Spanish", "", "")), ("ef_dora", "es"));
        assert_eq!(kokoro_voice(&ask("Japanese", "a young man", "")), ("jm_kumo", "ja"));
        assert_eq!(kokoro_voice(&ask("English", "", "bm_george")), ("bm_george", "en-gb"));
        assert_eq!(kokoro_voice(&ask("Mandarin", "", "")).1, "cmn");
        // 54 voices, 20 of them American English, as kokoro.cpp ships them.
        assert_eq!((KOKORO_VOICES.len(), KOKORO_VOICES.iter().filter(|v| v.2 == "en-us").count()), (54, 20));
    }
}
