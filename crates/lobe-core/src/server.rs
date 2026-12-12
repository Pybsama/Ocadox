//! Browser mode: the same UI over HTTP, for a headless box, development, or
//! your phone.
//!
//!   GET  /                 the UI (embedded in the binary)
//!   GET  /events?t=TOKEN   server-sent events
//!   POST /api/<method>     JSON array of arguments → {"ok": true, "result": ...}
//!
//! Normally it listens on 127.0.0.1 only. In LAN mode (phone access) it
//! listens on your network too, with a long pairing token that's kept in
//! `.lobe/lan-token` so a home-screen icon keeps working across restarts.
//! Every request needs the token either way.

use anyhow::Result;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream, StreamExt};
use crate::engine::API;
use crate::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use tokio_stream::wrappers::BroadcastStream;

#[derive(Clone)]
struct AppState {
    engine: Arc<Engine>,
    token: String,
    lan: bool,
}

const FILES: &[(&str, &str, &[u8])] = &[
    ("index.html", "text/html; charset=utf-8", include_bytes!("../../../ui/index.html")),
    ("app.css", "text/css", include_bytes!("../../../ui/app.css")),
    ("app.js", "text/javascript", include_bytes!("../../../ui/app.js")),
    ("bridge.js", "text/javascript", include_bytes!("../../../ui/bridge.js")),
    ("scan.js", "text/javascript", include_bytes!("../../../ui/scan.js")),
    ("manifest.webmanifest", "application/manifest+json", include_bytes!("../../../ui/manifest.webmanifest")),
    ("icon-192.png", "image/png", include_bytes!("../../../ui/icon-192.png")),
    ("icon-512.png", "image/png", include_bytes!("../../../ui/icon-512.png")),
    ("fonts/schibsted-grotesk-latin-400-normal.woff2", "font/woff2", include_bytes!("../../../ui/fonts/schibsted-grotesk-latin-400-normal.woff2")),
    ("fonts/schibsted-grotesk-latin-500-normal.woff2", "font/woff2", include_bytes!("../../../ui/fonts/schibsted-grotesk-latin-500-normal.woff2")),
    ("fonts/schibsted-grotesk-latin-700-normal.woff2", "font/woff2", include_bytes!("../../../ui/fonts/schibsted-grotesk-latin-700-normal.woff2")),
];

fn random_token(n: usize) -> String {
    (0..n).map(|_| format!("{:x}", rand::random::<u8>() % 16)).collect()
}

/// The pairing token for phone access: kept between restarts.
pub fn lan_token(engine: &Engine) -> String {
    let p = engine.cfg.read().unwrap().state_dir().join("lan-token");
    if let Some(t) = std::fs::read_to_string(&p).ok().map(|t| t.trim().to_string()).filter(|t| t.len() >= 32) {
        return t;
    }
    let t = random_token(48);
    let _ = std::fs::write(&p, &t);
    t
}

/// This machine's address on your network (no packets are sent).
pub fn lan_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("10.255.255.255:1").ok()?;
    s.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
}

/// A QR code for `text`, as SVG (for the app) or as text for the terminal.
pub fn qr_svg(text: &str) -> String {
    qrcode::QrCode::new(text.as_bytes()).map(|c| c.render::<qrcode::render::svg::Color>().min_dimensions(200, 200).dark_color(qrcode::render::svg::Color("#10183a")).light_color(qrcode::render::svg::Color("#ffffff")).build()).unwrap_or_default()
}

pub fn qr_text(text: &str) -> String {
    qrcode::QrCode::new(text.as_bytes()).map(|c| c.render::<char>().quiet_zone(true).module_dimensions(2, 1).dark_color('█').light_color(' ').build()).unwrap_or_default()
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/events", get(events))
        .route("/api/{method}", post(api))
        .route("/", get(|| async { file("index.html") }))
        .route("/{*path}", get(|Path(p): Path<String>| async move { file(&p) }))
        .layer(axum::middleware::from_fn_with_state(state.clone(), host_guard))
        .with_state(state)
}

/// `lobe serve`: local only, or on your network with `lan`.
pub async fn serve(engine: Arc<Engine>, port: u16, lan: bool) -> Result<()> {
    let token = if lan { lan_token(&engine) } else { random_token(24) };
    let ws = engine.cfg.read().unwrap().workspace.clone();
    // Editors (the VS Code extension) find the server and token here.
    let info = engine.cfg.read().unwrap().state_dir().join("serve.json");
    let _ = std::fs::write(&info, serde_json::to_string_pretty(&json!({"url": format!("http://127.0.0.1:{port}"), "port": port, "token": token, "pid": std::process::id()})).unwrap_or_default());
    let state = AppState { engine, token: token.clone(), lan };
    let bind = if lan { "0.0.0.0" } else { "127.0.0.1" };
    let listener = tokio::net::TcpListener::bind((bind, port)).await.map_err(|e| anyhow::anyhow!("Couldn't listen on {bind}:{port}: {e}"))?;
    println!("Lobe is running in browser mode.\nOpen: http://127.0.0.1:{port}/?t={token}\nWorkspace: {ws}");
    if lan {
        match lan_ip() {
            Some(ip) => {
                let url = format!("http://{ip}:{port}/?t={token}");
                println!("\nOn your phone (same Wi-Fi or Tailscale), scan this or open {url}\n{}", qr_text(&url));
                println!("Anyone with this link can drive Lobe, so keep it private. Delete .lobe/lan-token to make a new one.");
            }
            None => println!("Couldn't find this machine's network address. Use its IP with port {port} and ?t={token}."),
        }
    }
    println!("Press Ctrl+C to stop.");
    axum::serve(listener, router(state)).await?;
    Ok(())
}

/// Phone access from inside a running app: serve on the network in the
/// background. Returns the address to open and a stop handle.
pub async fn start_lan(engine: Arc<Engine>, port: u16) -> Result<(String, tokio::task::AbortHandle)> {
    let token = lan_token(&engine);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.map_err(|e| anyhow::anyhow!("Couldn't listen on port {port}: {e}"))?;
    let ip = lan_ip().map(|i| i.to_string()).unwrap_or_else(|| "this-computer".into());
    let url = format!("http://{ip}:{port}/?t={token}");
    let state = AppState { engine, token, lan: true };
    let h = tokio::spawn(async move {
        let _ = axum::serve(listener, router(state)).await;
    });
    Ok((url, h.abort_handle()))
}

/// Block DNS rebinding: only answer to localhost names (or, in LAN mode, to
/// addresses on your own network).
async fn host_guard(State(s): State<AppState>, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let name = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host).to_lowercase();
    let bare = name.trim_matches(['[', ']']);
    let own = lan_ip().map(|ip| ip.to_string() == bare).unwrap_or(false);
    let ok = ["127.0.0.1", "localhost", "[::1]"].contains(&name.as_str()) || (s.lan && (own || crate::net::is_local(bare)));
    if !ok {
        return (StatusCode::FORBIDDEN, "Forbidden host").into_response();
    }
    next.run(req).await
}

fn file(path: &str) -> Response {
    match FILES.iter().find(|(p, _, _)| *p == path) {
        Some((_, mime, bytes)) => Response::builder().header(header::CONTENT_TYPE, *mime).header(header::CACHE_CONTROL, "no-store").body(Body::from(*bytes)).unwrap(),
        None => (StatusCode::NOT_FOUND, "Not found").into_response(),
    }
}

async fn events(State(s): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Response {
    if q.get("t") != Some(&s.token) {
        return (StatusCode::UNAUTHORIZED, "Missing token").into_response();
    }
    let rx = s.engine.bus.subscribe();
    let history = stream::iter(s.engine.bus.history());
    let live = BroadcastStream::new(rx).filter_map(|r| async move { r.ok() });
    let stream: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> =
        Box::pin(history.chain(live).map(|e| Ok(Event::default().data(e.to_string()))));
    Sse::new(stream).keep_alive(axum::response::sse::KeepAlive::default()).into_response()
}

async fn api(State(s): State<AppState>, Path(method): Path<String>, headers: HeaderMap, body: Option<Json<Vec<Value>>>) -> Response {
    if headers.get("x-lobe-token").and_then(|v| v.to_str().ok()) != Some(s.token.as_str()) {
        return (StatusCode::UNAUTHORIZED, Json(json!({"ok": false, "error": "Missing or wrong token. Open the URL printed in the terminal."}))).into_response();
    }
    if !API.contains(&method.as_str()) {
        return (StatusCode::NOT_FOUND, Json(json!({"ok": false, "error": format!("Unknown API method {method}")}))).into_response();
    }
    let args = body.map(|Json(a)| a).unwrap_or_default();
    match s.engine.call(&method, args).await {
        Ok(r) => Json(json!({"ok": true, "result": r})).into_response(),
        Err(e) => Json(json!({"ok": false, "error": e.to_string()})).into_response(),
    }
}

/// `lobe node`: run on another computer so your main Lobe can see its GPU.
pub async fn node(port: u16, token_file: std::path::PathBuf) -> Result<()> {
    let token = match std::fs::read_to_string(&token_file).ok().map(|t| t.trim().to_string()).filter(|t| t.len() >= 32) {
        Some(t) => t,
        None => {
            let t = random_token(40);
            let _ = std::fs::write(&token_file, &t);
            t
        }
    };
    let monitor = Arc::new(crate::hw::Monitor::new(vec![], false));
    monitor.start(crate::events::Bus::new());
    let hostname = crate::proc::run_str(&["hostname"], None, 5).await.out.trim().to_string();
    let app = Router::new().route(
        "/node/stats",
        get({
            let token = token.clone();
            let monitor = monitor.clone();
            move |headers: HeaderMap| async move {
                if headers.get("x-lobe-token").and_then(|v| v.to_str().ok()) != Some(token.as_str()) {
                    return (StatusCode::UNAUTHORIZED, "Wrong token").into_response();
                }
                let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(2)).build().unwrap();
                let tags: Option<Value> = match http.get("http://127.0.0.1:11434/api/tags").send().await {
                    Ok(r) => r.json().await.ok(),
                    Err(_) => None,
                };
                let models: Vec<Value> = tags.as_ref().and_then(|t| t["models"].as_array()).into_iter().flatten().filter_map(|m| m["name"].as_str().map(|s| json!(s))).collect();
                Json(json!({"hostname": hostname, "hw": monitor.last(), "ollama_up": tags.is_some(), "ollama_models": models})).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.map_err(|e| anyhow::anyhow!("Couldn't listen on port {port}: {e}"))?;
    let ip = lan_ip().map(|i| i.to_string()).unwrap_or_else(|| "this-computer".into());
    println!("Lobe node is running.\n\nOn your main computer, open Limits > Machines > Add a machine and enter:\n  Address: http://{ip}:{port}\n  Token:   {token}\n\nAlso let your main computer reach this machine's Ollama: start it with OLLAMA_HOST=0.0.0.0\n(on Windows: setx OLLAMA_HOST 0.0.0.0, then restart Ollama).\nPress Ctrl+C to stop.");
    axum::serve(listener, app).await?;
    Ok(())
}
