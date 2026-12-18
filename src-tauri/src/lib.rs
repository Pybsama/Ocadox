//! Ocadox desktop app.
//!
//! The window shows the same vanilla HTML/CSS/JS interface as browser mode.
//! JavaScript calls `ocadox_call(method, args)`, which goes straight to
//! `Engine::call`; engine events are batched every 50 ms and sent to the
//! window as `ocadox-event`.
//!
//!   ocadox-app                         uses ./ocadox.config.json or ~/.config/ocadox/config.json
//!   ocadox-app --demo                  simulated GPU and scripted models
//!   ocadox-app --workspace=PATH --config=FILE
//!
//! The corner chat: a small Ocadox bubble that stays over other windows, in
//! the bottom-right corner until you drag it somewhere else (Ocadox remembers
//! where, per computer). Click it to ask or give a task without
//! opening the app; "Open Ocadox" brings the full window back. While it's on,
//! closing the window hides it instead of quitting (quit from the tray icon).
//!
//! Updates: release builds that were signed for the updater check GitHub
//! Releases at start and offer the new version in the header. Builds without
//! an updater key (your own `cargo build`) skip this.

use ocadox_core::{engine::API, Config, Engine};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tauri::{Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

struct Ocadox(Arc<Engine>);

/// Whether this build was made with an updater key, so updates can be checked.
fn updates_enabled(app: &tauri::AppHandle) -> bool {
    app.config().plugins.0.get("updater").and_then(|u| u["pubkey"].as_str()).map(|k| !k.trim().is_empty()).unwrap_or(false)
}

async fn check_for_update(app: tauri::AppHandle) {
    use tauri_plugin_updater::UpdaterExt;
    let Ok(updater) = app.updater() else { return };
    if let Ok(Some(u)) = updater.check().await {
        let notes: String = u.body.clone().unwrap_or_default().chars().take(400).collect();
        let _ = app.emit("ocadox-event", vec![serde_json::json!({"type": "app-update", "version": u.version, "current": u.current_version, "notes": notes})]);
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

/// Open Ocadox on another folder (one you picked, or a copy of the project):
/// start a new window of the app there, with that folder's config if it has
/// one, and close this one.
#[tauri::command]
fn open_folder(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = std::path::Path::new(&path);
    if !dir.is_dir() {
        return Err(format!("There's no folder at {path}."));
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(format!("--workspace={path}"));
    ocadox_core::oldname::move_project(dir);
    // So the app starts here next time too.
    let _ = ocadox_core::projects::remember(&path);
    let cfg = dir.join("ocadox.config.json");
    if cfg.is_file() {
        cmd.arg(format!("--config={}", cfg.display()));
    }
    cmd.spawn().map_err(|e| format!("Couldn't open Ocadox there: {e}"))?;
    app.exit(0);
    Ok(())
}

#[tauri::command]
async fn ocadox_call(state: State<'_, Ocadox>, method: String, args: Vec<Value>) -> Result<Value, String> {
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

/// Where the bubble is and whether it's open. The bubble's spot is saved per
/// computer, in the app's config folder, not in a project.
struct MiniState {
    open: bool,
    /// Set when you start dragging the bubble; moves after that are yours.
    dragging: bool,
    /// The bubble's top-left corner, in logical pixels.
    spot: Option<(f64, f64)>,
    /// Bumped on each move, so only the last one in a drag is saved.
    generation: u64,
}

fn mini_state() -> &'static std::sync::Mutex<MiniState> {
    static S: std::sync::OnceLock<std::sync::Mutex<MiniState>> = std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(MiniState { open: false, dragging: false, spot: None, generation: 0 }))
}

fn spot_file(app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("corner-chat.json"))
}

fn load_spot(app: &tauri::AppHandle) -> Option<(f64, f64)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(spot_file(app)?).ok()?).ok()?;
    Some((v["x"].as_f64()?, v["y"].as_f64()?))
}

fn save_spot(app: &tauri::AppHandle, spot: Option<(f64, f64)>) {
    let Some(f) = spot_file(app) else { return };
    match spot {
        Some((x, y)) => {
            if let Some(d) = f.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(f, serde_json::json!({"x": x, "y": y}).to_string());
        }
        None => {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// A screen's work area (without the taskbar or dock) in logical pixels.
fn work_area(m: &tauri::Monitor) -> (f64, f64, f64, f64) {
    let s = m.scale_factor();
    let a = m.work_area();
    (a.position.x as f64 / s, a.position.y as f64 / s, a.size.width as f64 / s, a.size.height as f64 / s)
}

/// The screen a point is on, if any (a screen may have been unplugged).
fn screen_at(w: &tauri::WebviewWindow, x: f64, y: f64) -> Option<(f64, f64, f64, f64)> {
    w.available_monitors().ok()?.iter().map(work_area).find(|(ax, ay, aw, ah)| x >= *ax && y >= *ay && x < ax + aw && y < ay + ah)
}

/// The bubble window's size. GTK (Linux) won't make a window smaller than
/// 200 px, and its sizes land a moment late, so it's fixed per system rather
/// than read back. The bubble is drawn in the window's bottom-right corner.
fn bubble_size(_w: &tauri::WebviewWindow) -> (f64, f64) {
    if cfg!(target_os = "linux") {
        (200.0, 200.0)
    } else {
        BUBBLE
    }
}

/// The bottom-right corner of the main screen, above the taskbar.
fn corner_spot(w: &tauri::WebviewWindow, size: (f64, f64)) -> Option<(f64, f64)> {
    let m = w.primary_monitor().ok()??;
    let (ax, ay, aw, ah) = work_area(&m);
    Some((ax + aw - size.0 - MARGIN, ay + ah - size.1 - MARGIN))
}

/// Put the bubble where you left it (if that's still on a screen), or in the corner.
fn place_bubble(w: &tauri::WebviewWindow) {
    let _ = w.set_size(tauri::LogicalSize::new(BUBBLE.0, BUBBLE.1));
    let size = bubble_size(w);
    let saved = mini_state().lock().unwrap().spot.or_else(|| load_spot(w.app_handle()));
    // The bubble itself is in the window's bottom-right corner.
    let valid = saved.filter(|(x, y)| screen_at(w, x + size.0 - BUBBLE.0 / 2.0, y + size.1 - BUBBLE.1 / 2.0).is_some());
    mini_state().lock().unwrap().spot = valid;
    if let Some((x, y)) = valid.or_else(|| corner_spot(w, size)) {
        let _ = w.set_position(tauri::LogicalPosition::new(x, y));
    }
}

/// Open the chat next to the bubble, growing toward the middle of its screen
/// and kept on that screen.
fn place_panel(w: &tauri::WebviewWindow) {
    // Where the bubble is on screen (it's in the window's bottom-right corner).
    let size = bubble_size(w);
    let (wx, wy) = match mini_state().lock().unwrap().spot {
        Some(s) => s,
        None => match corner_spot(w, size) {
            Some(s) => s,
            None => return,
        },
    };
    let (bx, by) = (wx + size.0 - BUBBLE.0, wy + size.1 - BUBBLE.1);
    let _ = w.set_size(tauri::LogicalSize::new(PANEL.0, PANEL.1));
    let Some((ax, ay, aw, ah)) = screen_at(w, bx + BUBBLE.0 / 2.0, by + BUBBLE.1 / 2.0).or_else(|| w.primary_monitor().ok().flatten().map(|m| work_area(&m))) else { return };
    // Right half: line up the right edges; bottom half: the bottom edges.
    let x = if bx + BUBBLE.0 / 2.0 > ax + aw / 2.0 { bx + BUBBLE.0 - PANEL.0 } else { bx };
    let y = if by + BUBBLE.1 / 2.0 > ay + ah / 2.0 { by + BUBBLE.1 - PANEL.1 } else { by };
    let x = x.clamp(ax, (ax + aw - PANEL.0).max(ax));
    let y = y.clamp(ay, (ay + ah - PANEL.1).max(ay));
    let _ = w.set_position(tauri::LogicalPosition::new(x, y));
}

fn place_mini(w: &tauri::WebviewWindow, open: bool) {
    {
        let mut s = mini_state().lock().unwrap();
        s.open = open;
        s.dragging = false;
    }
    if open {
        place_panel(w)
    } else {
        place_bubble(w)
    }
}

/// The bubble moved. After you start dragging it, remember the new spot
/// (saved once it stops moving).
fn mini_moved(w: &tauri::WebviewWindow, pos: tauri::PhysicalPosition<i32>) {
    let scale = w.scale_factor().unwrap_or(1.0);
    let spot = (pos.x as f64 / scale, pos.y as f64 / scale);
    let gen = {
        let mut s = mini_state().lock().unwrap();
        if s.open || !s.dragging {
            return;
        }
        s.spot = Some(spot);
        s.generation += 1;
        s.generation
    };
    let app = w.app_handle().clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        if mini_state().lock().unwrap().generation == gen {
            save_spot(&app, Some(spot));
        }
    });
}

/// Start dragging the bubble (it follows the mouse until you let go).
#[tauri::command]
fn mini_drag(app: tauri::AppHandle) -> Result<(), String> {
    let w = app.get_webview_window("mini").ok_or("The corner chat isn't running.")?;
    mini_state().lock().unwrap().dragging = true;
    w.start_dragging().map_err(|e| e.to_string())
}

/// Put the bubble back in the corner.
fn mini_to_corner(app: &tauri::AppHandle) {
    mini_state().lock().unwrap().spot = None;
    save_spot(app, None);
    if let Some(w) = app.get_webview_window("mini") {
        place_mini(&w, false);
        let _ = w.emit("mini-shrink", ());
    }
}

fn make_mini(app: &tauri::AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    if let Some(w) = app.get_webview_window("mini") {
        return Ok(w);
    }
    let w = WebviewWindowBuilder::new(app, "mini", WebviewUrl::App("mini.html".into()))
        .title("Ocadox chat")
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .visible(false)
        .inner_size(BUBBLE.0, BUBBLE.1)
        .min_inner_size(BUBBLE.0, BUBBLE.1)
        .build()?;
    w.on_window_event({
        let w2 = w.clone();
        move |e| {
            if let tauri::WindowEvent::Moved(pos) = e {
                mini_moved(&w2, *pos);
            }
        }
    });
    place_mini(&w, false);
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
    place_mini(&w, open);
    if open {
        let _ = w.set_focus();
    }
    Ok(())
}

/// Open the terminal app (`ocadox chat`) on the open project in a new terminal window.
#[tauri::command]
fn open_terminal(state: State<'_, Ocadox>) -> Result<(), String> {
    let ws = state.0.cfg.read().unwrap().workspace.clone();
    ocadox_core::launch::open_terminal(std::path::Path::new(&ws)).map_err(|e| e.to_string())
}

/// A desktop shortcut that opens the terminal app on the open project.
#[tauri::command]
fn terminal_shortcut(state: State<'_, Ocadox>) -> Result<String, String> {
    let ws = std::path::PathBuf::from(state.0.cfg.read().unwrap().workspace.clone());
    let name = format!("Ocadox - {}", ws.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "project".into()));
    ocadox_core::launch::make_shortcut(&ws, &name, None).map(|p| p.display().to_string()).map_err(|e| e.to_string())
}

/// Bring the full Ocadox window back (from the corner chat).
#[tauri::command]
fn show_main(app: tauri::AppHandle) {
    show_main_window(&app);
}

/// Turn the corner chat on or off, and remember it.
#[tauri::command]
fn set_corner_chat(app: tauri::AppHandle, state: State<'_, Ocadox>, on: bool) -> Result<(), String> {
    state.0.cfg.write().unwrap().corner_chat = on;
    state.0.cfg.read().unwrap().persist(|raw| raw["corner_chat"] = serde_json::json!(on));
    let w = make_mini(&app).map_err(|e| e.to_string())?;
    if on {
        place_mini(&w, false);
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
    let open = MenuItem::with_id(app, "open", "Open Ocadox", true, None::<&str>)?;
    let chat = MenuItem::with_id(app, "chat", "Show or hide the corner chat", true, None::<&str>)?;
    let corner = MenuItem::with_id(app, "corner", "Put the Ocadox circle back in the corner", true, None::<&str>)?;
    let term = MenuItem::with_id(app, "terminal", "Open Ocadox in a terminal", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Ocadox", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &term, &chat, &corner, &quit])?;
    let mut b = TrayIconBuilder::with_id("ocadox").tooltip("Ocadox").menu(&menu).show_menu_on_left_click(false);
    if let Some(icon) = app.default_window_icon() {
        b = b.icon(icon.clone());
    }
    b.on_menu_event(|app, e| match e.id.as_ref() {
        "open" => show_main_window(app),
        "chat" => {
            let on = !app.state::<Ocadox>().0.cfg.read().unwrap().corner_chat;
            let _ = set_corner_chat(app.clone(), app.state::<Ocadox>(), on);
        }
        "corner" => mini_to_corner(app),
        "terminal" => {
            if let Err(e) = open_terminal(app.state::<Ocadox>()) {
                let _ = app.emit("ocadox-event", serde_json::json!({"type": "log", "level": "warn", "text": e}));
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
    // Started from the menu or a shortcut (no folder given, and not inside a
    // project with its own config): open the folder you had open last.
    if !o.demo && o.workspace.is_none() && o.config.is_none() && !std::path::Path::new("ocadox.config.json").is_file() {
        if let Some(last) = ocadox_core::projects::last() {
            let own = std::path::Path::new(&last).join("ocadox.config.json");
            if own.is_file() {
                o.config = Some(own.to_string_lossy().into_owned());
            }
            o.workspace = Some(last);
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
        // First run: start empty; the setup wizard writes ocadox.config.json.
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
            eprintln!("Ocadox couldn't load its config: {e}");
            std::process::exit(1);
        }
    };
    let demo = o.demo;
    if !demo {
        let _ = ocadox_core::projects::remember(&cfg.workspace);
    }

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
                ocadox_core::messages::start(engine.clone());
                // Editors and `ocadox mcp` talk to this app instead of starting their own Ocadox.
                if let Err(e) = ocadox_core::server::serve_local(engine.clone()).await {
                    eprintln!("Ocadox couldn't open its local port for editors: {e}");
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
                                let _ = handle.emit("ocadox-event", std::mem::take(&mut batch));
                            }
                        }
                    }
                }
            });
            let corner = engine.cfg.read().unwrap().corner_chat;
            app.manage(Ocadox(engine));
            // The tray icon is how you quit while the window is hidden.
            // On Linux the tray needs libayatana-appindicator; without it the
            // tray library panics, so carry on without a tray instead.
            let h = app.handle().clone();
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tray(&h))) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => eprintln!("Ocadox couldn't add its tray icon: {e}"),
                Err(_) => {
                    eprintln!("Ocadox couldn't add its tray icon (on Linux, install libayatana-appindicator3). Closing the window quits Ocadox.");
                    NO_TRAY.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            if corner {
                match make_mini(app.handle()) {
                    Ok(w) => {
                        let _ = w.show();
                    }
                    Err(e) => eprintln!("Ocadox couldn't open the corner chat: {e}"),
                }
            }
            Ok(())
        })
        // With the corner chat on, closing the window hides it; the chat and
        // your workers keep going. Quit from the tray icon.
        .on_window_event(|w, e| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                let corner = w.app_handle().state::<Ocadox>().0.cfg.read().unwrap().corner_chat;
                // Without a tray there'd be no way to quit, so closing quits.
                if w.label() == "main" && corner && !NO_TRAY.load(std::sync::atomic::Ordering::SeqCst) {
                    api.prevent_close();
                    let _ = w.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![ocadox_call, app_update_install, open_folder, mini_open, mini_drag, show_main, set_corner_chat, open_terminal, terminal_shortcut])
        .run(tauri::generate_context!())
        .expect("error while running Ocadox");
}
