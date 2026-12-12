//! Browser mode: the same UI over a local HTTP server, for a headless box, a
//! second machine through an SSH tunnel, or development.
//!
//!   GET  /                 the UI (embedded in the binary)
//!   GET  /events?t=TOKEN   server-sent events
//!   POST /api/<method>     JSON array of arguments → {"ok": true, "result": ...}
//!
//! Listens on 127.0.0.1 only, and every request needs the session token
//! printed at start, so other sites and users can't drive your agents.

use anyhow::Result;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream, StreamExt};
use lobe_core::engine::API;
use lobe_core::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use tokio_stream::wrappers::BroadcastStream;

#[derive(Clone)]
struct AppState {
    engine: Arc<Engine>,
    token: String,
}

const FILES: &[(&str, &str, &[u8])] = &[
    ("index.html", "text/html; charset=utf-8", include_bytes!("../../../ui/index.html")),
    ("app.css", "text/css", include_bytes!("../../../ui/app.css")),
    ("app.js", "text/javascript", include_bytes!("../../../ui/app.js")),
    ("bridge.js", "text/javascript", include_bytes!("../../../ui/bridge.js")),
    ("scan.js", "text/javascript", include_bytes!("../../../ui/scan.js")),
    ("fonts/schibsted-grotesk-latin-400-normal.woff2", "font/woff2", include_bytes!("../../../ui/fonts/schibsted-grotesk-latin-400-normal.woff2")),
    ("fonts/schibsted-grotesk-latin-500-normal.woff2", "font/woff2", include_bytes!("../../../ui/fonts/schibsted-grotesk-latin-500-normal.woff2")),
    ("fonts/schibsted-grotesk-latin-700-normal.woff2", "font/woff2", include_bytes!("../../../ui/fonts/schibsted-grotesk-latin-700-normal.woff2")),
];

pub async fn serve(engine: Arc<Engine>, port: u16) -> Result<()> {
    let token: String = (0..24).map(|_| format!("{:x}", rand::random::<u8>() % 16)).collect();
    let ws = engine.cfg.read().unwrap().workspace.clone();
    // Editors (the VS Code extension) find the server and token here.
    let info = engine.cfg.read().unwrap().state_dir().join("serve.json");
    let _ = std::fs::write(&info, serde_json::to_string_pretty(&json!({"url": format!("http://127.0.0.1:{port}"), "port": port, "token": token, "pid": std::process::id()})).unwrap_or_default());
    let state = AppState { engine, token: token.clone() };
    let app = Router::new()
        .route("/events", get(events))
        .route("/api/{method}", post(api))
        .route("/", get(|| async { file("index.html") }))
        .route("/{*path}", get(|Path(p): Path<String>| async move { file(&p) }))
        .layer(axum::middleware::from_fn(host_guard))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.map_err(|e| anyhow::anyhow!("Couldn't listen on 127.0.0.1:{port}: {e}"))?;
    println!("Lobe is running in browser mode.\nOpen: http://127.0.0.1:{port}/?t={token}\nWorkspace: {ws}\nPress Ctrl+C to stop.");
    axum::serve(listener, app).await?;
    Ok(())
}

/// Block DNS rebinding: only answer to localhost names.
async fn host_guard(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let name = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host).to_lowercase();
    if !["127.0.0.1", "localhost", "[::1]"].contains(&name.as_str()) {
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
