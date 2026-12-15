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
//! The corner chat: a small Lobe bubble that stays in the bottom-right corner
//! of the screen, over other windows. Click it to ask or give a task without
//! opening the app; "Open Lobe" brings the full window back. While it's on,
//! closing the window hides it instead of quitting (quit from the tray icon).
//!
//! Updates: release builds that were signed for the updater check GitHub
//! Releases at start and offer the new version in the header. Builds without
//! an updater key (your own `cargo build`) skip this.

use lobe_core::{engine::API, Config, Engine};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tauri::{Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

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

/// Set when the tray icon couldn't be made.
static NO_TRAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The corner chat's two sizes: the bubble, and the open chat.
const BUBBLE: (f64, f64) = (76.0, 76.0);
const PANEL: (f64, f64) = (400.0, 560.0);
const MARGIN: f64 = 20.0;

/// Put the corner chat in the bottom-right corner of the main screen, above the taskbar.
fn place_mini(w: &tauri::WebviewWindow, size: (f64, f64)) {
    let _ = w.set_size(tauri::LogicalSize::new(size.0, size.1));
    if let Ok(Some(m)) = w.primary_monitor() {
        let scale = m.scale_factor();
        let area = m.work_area();
        let x = area.position.x as f64 / scale + area.size.width as f64 / scale - size.0 - MARGIN;
        let y = area.position.y as f64 / scale + area.size.height as f64 / scale - size.1 - MARGIN;
        let _ = w.set_position(tauri::LogicalPosition::new(x, y));
    }
}

fn make_mini(app: &tauri::AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    if let Some(w) = app.get_webview_window("mini") {
        return Ok(w);
    }
    let w = WebviewWindowBuilder::new(app, "mini", WebviewUrl::App("mini.html".into()))
        .title("Lobe chat")
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .visible(false)
        .inner_size(BUBBLE.0, BUBBLE.1)
        .build()?;
    place_mini(&w, BUBBLE);
    Ok(w)
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Open the corner chat, or shrink it back to the bubble.
#[tauri::command]
fn mini_open(app: tauri::AppHandle, open: bool) -> Result<(), String> {
    let w = app.get_webview_window("mini").ok_or("The corner chat isn't running.")?;
    place_mini(&w, if open { PANEL } else { BUBBLE });
    if open {
        let _ = w.set_focus();
    }
    Ok(())
}

/// Open the terminal app (`lobe chat`) on the open project in a new terminal window.
#[tauri::command]
fn open_terminal(state: State<'_, Lobe>) -> Result<(), String> {
    let ws = state.0.cfg.read().unwrap().workspace.clone();
    lobe_core::launch::open_terminal(std::path::Path::new(&ws)).map_err(|e| e.to_string())
}

/// A desktop shortcut that opens the terminal app on the open project.
#[tauri::command]
fn terminal_shortcut(state: State<'_, Lobe>) -> Result<String, String> {
    let ws = std::path::PathBuf::from(state.0.cfg.read().unwrap().workspace.clone());
    let name = format!("Lobe - {}", ws.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "project".into()));
    lobe_core::launch::make_shortcut(&ws, &name, None).map(|p| p.display().to_string()).map_err(|e| e.to_string())
}

/// Bring the full Lobe window back (from the corner chat).
#[tauri::command]
fn show_main(app: tauri::AppHandle) {
    show_main_window(&app);
}

/// Turn the corner chat on or off, and remember it.
#[tauri::command]
fn set_corner_chat(app: tauri::AppHandle, state: State<'_, Lobe>, on: bool) -> Result<(), String> {
    state.0.cfg.write().unwrap().corner_chat = on;
    state.0.cfg.read().unwrap().persist(|raw| raw["corner_chat"] = serde_json::json!(on));
    let w = make_mini(&app).map_err(|e| e.to_string())?;
    if on {
        place_mini(&w, BUBBLE);
        w.show().map_err(|e| e.to_string())?;
    } else {
        w.hide().map_err(|e| e.to_string())?;
        show_main_window(&app);
    }
    Ok(())
}

fn tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    let open = MenuItem::with_id(app, "open", "Open Lobe", true, None::<&str>)?;
    let chat = MenuItem::with_id(app, "chat", "Show or hide the corner chat", true, None::<&str>)?;
    let term = MenuItem::with_id(app, "terminal", "Open Lobe in a terminal", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Lobe", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &term, &chat, &quit])?;
    let mut b = TrayIconBuilder::with_id("lobe").tooltip("Lobe").menu(&menu).show_menu_on_left_click(false);
    if let Some(icon) = app.default_window_icon() {
        b = b.icon(icon.clone());
    }
    b.on_menu_event(|app, e| match e.id.as_ref() {
        "open" => show_main_window(app),
        "chat" => {
            let on = !app.state::<Lobe>().0.cfg.read().unwrap().corner_chat;
            let _ = set_corner_chat(app.clone(), app.state::<Lobe>(), on);
        }
        "terminal" => {
            if let Err(e) = open_terminal(app.state::<Lobe>()) {
                let _ = app.emit("lobe-event", serde_json::json!({"type": "log", "level": "warn", "text": e}));
            }
        }
        "quit" => app.exit(0),
        _ => {}
    })
    .on_tray_icon_event(|t, e| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            show_main_window(t.app_handle());
        }
    })
    .build(app)?;
    Ok(())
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
                // Editors and `lobe mcp` talk to this app instead of starting their own Lobe.
                if let Err(e) = lobe_core::server::serve_local(engine.clone()).await {
                    eprintln!("Lobe couldn't open its local port for editors: {e}");
                }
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
            let corner = engine.cfg.read().unwrap().corner_chat;
            app.manage(Lobe(engine));
            // The tray icon is how you quit while the window is hidden.
            // On Linux the tray needs libayatana-appindicator; without it the
            // tray library panics, so carry on without a tray instead.
            let h = app.handle().clone();
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tray(&h))) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => eprintln!("Lobe couldn't add its tray icon: {e}"),
                Err(_) => {
                    eprintln!("Lobe couldn't add its tray icon (on Linux, install libayatana-appindicator3). Closing the window quits Lobe.");
                    NO_TRAY.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            if corner {
                match make_mini(app.handle()) {
                    Ok(w) => {
                        let _ = w.show();
                    }
                    Err(e) => eprintln!("Lobe couldn't open the corner chat: {e}"),
                }
            }
            Ok(())
        })
        // With the corner chat on, closing the window hides it; the chat and
        // your workers keep going. Quit from the tray icon.
        .on_window_event(|w, e| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                let corner = w.app_handle().state::<Lobe>().0.cfg.read().unwrap().corner_chat;
                // Without a tray there'd be no way to quit, so closing quits.
                if w.label() == "main" && corner && !NO_TRAY.load(std::sync::atomic::Ordering::SeqCst) {
                    api.prevent_close();
                    let _ = w.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![lobe_call, app_update_install, open_folder, mini_open, show_main, set_corner_chat, open_terminal, terminal_shortcut])
        .run(tauri::generate_context!())
        .expect("error while running Lobe");
}
