//! Lobe desktop app.
//!
//! The window shows the same vanilla HTML/CSS/JS interface as browser mode.
//! JavaScript calls `lobe_call(method, args)`, which goes straight to
//! `Engine::call`; engine events are batched every 50 ms and sent to the
//! window as `lobe-event`.
//!
//!   lobe-app                         uses ./lobe.config.json or ~/.config/lobe/config.json
//!   lobe-app --demo                  simulated GPU and scripted models
//!   lobe-app --workspace=PATH --config=FILE
//!
//! Updates: release builds that were signed for the updater check GitHub
//! Releases at start and offer the new version in the header. Builds without
//! an updater key (your own `cargo build`) skip this.

use lobe_core::{engine::API, Config, Engine};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tauri::{Emitter, Manager, State};

struct Lobe(Arc<Engine>);

/// Whether this build was made with an updater key, so updates can be checked.
fn updates_enabled(app: &tauri::AppHandle) -> bool {
    app.config().plugins.0.get("updater").and_then(|u| u["pubkey"].as_str()).map(|k| !k.trim().is_empty()).unwrap_or(false)
}

async fn check_for_update(app: tauri::AppHandle) {
    use tauri_plugin_updater::UpdaterExt;
    let Ok(updater) = app.updater() else { return };
    if let Ok(Some(u)) = updater.check().await {
        let notes: String = u.body.clone().unwrap_or_default().chars().take(400).collect();
        let _ = app.emit("lobe-event", vec![serde_json::json!({"type": "app-update", "version": u.version, "current": u.current_version, "notes": notes})]);
    }
}

#[tauri::command]
async fn app_update_install(app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_updater::UpdaterExt;
    if !updates_enabled(&app) {
        return Err("This build doesn't update itself. Download the new version from GitHub Releases.".into());
    }
    let u = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?.ok_or("You're already on the newest version.")?;
    u.download_and_install(|_, _| {}, || {}).await.map_err(|e| format!("The update couldn't be installed: {e}"))?;
    app.restart();
}

/// Open Lobe on another folder (a copy of the project): start a new window of
/// the app there, with that folder's config if it has one, and close this one.
#[tauri::command]
fn open_folder(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = std::path::Path::new(&path);
    if !dir.is_dir() {
        return Err(format!("There's no folder at {path}."));
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(format!("--workspace={path}"));
    let cfg = dir.join("lobe.config.json");
    if cfg.is_file() {
        cmd.arg(format!("--config={}", cfg.display()));
    }
    cmd.spawn().map_err(|e| format!("Couldn't open Lobe there: {e}"))?;
    app.exit(0);
    Ok(())
}

#[tauri::command]
async fn lobe_call(state: State<'_, Lobe>, method: String, args: Vec<Value>) -> Result<Value, String> {
    if !API.contains(&method.as_str()) {
        return Err(format!("Unknown method {method}"));
    }
    state.0.call(&method, args).await.map_err(|e| e.to_string())
}

struct Opts {
    demo: bool,
    workspace: Option<String>,
    config: Option<String>,
}

fn opts() -> Opts {
    let mut o = Opts { demo: false, workspace: None, config: None };
    for a in std::env::args().skip(1) {
        if a == "--demo" {
            o.demo = true;
        } else if let Some(v) = a.strip_prefix("--workspace=") {
            o.workspace = Some(v.into());
        } else if let Some(v) = a.strip_prefix("--config=") {
            o.config = Some(v.into());
        }
    }
    o
}

const DEMO_CONFIG: &str = include_str!("../../config/demo.config.json");

fn load_config(o: &Opts) -> anyhow::Result<Config> {
    if o.demo {
        let raw: Value = serde_json::from_str(DEMO_CONFIG)?;
        let ws = o.workspace.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default().to_string_lossy().into_owned());
        return Config::from_json(raw, None, Some(&ws));
    }
    match Config::find(o.config.as_deref()) {
        Some(p) => Config::load(&p, o.workspace.as_deref()),
        // First run: start empty; the setup wizard writes lobe.config.json.
        None => {
            let ws = o.workspace.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default().to_string_lossy().into_owned());
            Ok(Config::fresh(&ws))
        }
    }
}

pub fn run() {
    let o = opts();
    let cfg = match load_config(&o) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Lobe couldn't load its config: {e}");
            std::process::exit(1);
        }
    };
    let demo = o.demo;

    tauri::Builder::default()
        .setup(move |app| {
            if updates_enabled(app.handle()) && !demo {
                app.handle().plugin(tauri_plugin_updater::Builder::new().build())?;
                let h = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    // Give the window a moment to start listening.
                    tokio::time::sleep(Duration::from_secs(8)).await;
                    check_for_update(h).await;
                });
            }
            let engine = Engine::new(cfg, demo);
            let handle = app.handle().clone();
            let mut rx = engine.bus.subscribe();
            tauri::async_runtime::block_on(async {
                engine.start();
                lobe_core::messages::start(engine.clone());
            });
            // Forward engine events to the window in small batches. Consecutive
            // tokens from the same step are merged to keep IPC traffic low.
            tauri::async_runtime::spawn(async move {
                let mut batch: Vec<Value> = vec![];
                let mut tick = tokio::time::interval(Duration::from_millis(50));
                loop {
                    tokio::select! {
                        ev = rx.recv() => match ev {
                            Ok(e) => {
                                let merge = e["type"] == "token"
                                    && batch.last().map(|l| l["type"] == "token" && l["stepId"] == e["stepId"]).unwrap_or(false);
                                if merge {
                                    let last = batch.last_mut().unwrap();
                                    let t = format!("{}{}", last["text"].as_str().unwrap_or(""), e["text"].as_str().unwrap_or(""));
                                    last["text"] = Value::String(t);
                                } else {
                                    batch.push(e);
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(_) => break,
                        },
                        _ = tick.tick() => {
                            if !batch.is_empty() {
                                let _ = handle.emit("lobe-event", std::mem::take(&mut batch));
                            }
                        }
                    }
                }
            });
            app.manage(Lobe(engine));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![lobe_call, app_update_install, open_folder])
        .run(tauri::generate_context!())
        .expect("error while running Lobe");
}
