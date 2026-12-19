//! Browser mode: the same UI over HTTP, for a headless box, development, or
//! your phone.
//!
//!   GET  /                 the UI (embedded in the binary)
//!   GET  /events?t=TOKEN   server-sent events
//!   POST /api/<method>     JSON array of arguments → {"ok": true, "result": ...}
//!
//! Normally it listens on 127.0.0.1 only. In LAN mode (phone access) it
//! listens on your network too, with a long pairing token that's kept in
//! `.ocadox/lan-token` so a home-screen icon keeps working across restarts.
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
    ("commands.js", "text/javascript", include_bytes!("../../../ui/commands.js")),
    ("app.js", "text/javascript", include_bytes!("../../../ui/app.js")),
    ("bridge.js", "text/javascript", include_bytes!("../../../ui/bridge.js")),
    ("scan.js", "text/javascript", include_bytes!("../../../ui/scan.js")),
    ("mini.html", "text/html; charset=utf-8", include_bytes!("../../../ui/mini.html")),
    ("mini.css", "text/css", include_bytes!("../../../ui/mini.css")),
    ("mini.js", "text/javascript", include_bytes!("../../../ui/mini.js")),
    ("m.html", "text/html; charset=utf-8", include_bytes!("../../../ui/m.html")),
    ("m.css", "text/css", include_bytes!("../../../ui/m.css")),
    ("m.js", "text/javascript", include_bytes!("../../../ui/m.js")),
    ("manifest.webmanifest", "application/manifest+json", include_bytes!("../../../ui/manifest.webmanifest")),
    ("icon-192.png", "image/png", include_bytes!("../../../ui/icon-192.png")),
    ("icon-512.png", "image/png", include_bytes!("../../../ui/icon-512.png")),
    ("fonts/schibsted-grotesk-latin-400-normal.woff2", "font/woff2", include_bytes!("../../../ui/fonts/schibsted-grotesk-latin-400-normal.woff2")),
    ("fonts/schibsted-grotesk-latin-500-normal.woff2", "font/woff2", include_bytes!("../../../ui/fonts/schibsted-grotesk-latin-500-normal.woff2")),
    ("fonts/schibsted-grotesk-latin-700-normal.woff2", "font/woff2", include_bytes!("../../../ui/fonts/schibsted-grotesk-latin-700-normal.woff2")),
    ("vendor/xterm/xterm.js", "text/javascript", include_bytes!("../../../ui/vendor/xterm/xterm.js")),
    ("vendor/xterm/addon-fit.js", "text/javascript", include_bytes!("../../../ui/vendor/xterm/addon-fit.js")),
    ("vendor/xterm/xterm.css", "text/css", include_bytes!("../../../ui/vendor/xterm/xterm.css")),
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

/// This machine's Tailscale address, if Tailscale is running. Asks the
/// system which address it would use to reach Tailscale's own DNS server
/// (100.100.100.100), which only goes through the Tailscale network; no
/// packets are sent.
pub fn tailscale_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("100.100.100.100:53").ok()?;
    let ip = s.local_addr().ok()?.ip();
    match ip {
        std::net::IpAddr::V4(v) if v.octets()[0] == 100 && (64..128).contains(&v.octets()[1]) => Some(ip),
        _ => None,
    }
}

/// The link a phone opens: your home address, plus your Tailscale address
/// (`away=`) so the Ocadox phone app can reach you when you're out.
pub fn phone_link(port: u16, token: &str) -> Option<String> {
    // On a VPS the "home" address is its public one: phones use Tailscale there.
    let home = lan_ip().filter(|ip| crate::net::is_local(&ip.to_string()));
    let away = tailscale_ip();
    let first = home.filter(|h| Some(*h) != away).or(away)?;
    let mut url = format!("http://{first}:{port}/?t={token}");
    if let Some(a) = away.filter(|a| *a != first) {
        url.push_str(&format!("&away={a}"));
    }
    Some(url)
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
        // Ocadox as a phone chat (the phone app opens this).
        .route("/m", get(|| async { file("m.html") }))
        .route("/{*path}", get(|Path(p): Path<String>| async move { file(&p) }))
        .layer(axum::middleware::from_fn_with_state(state.clone(), host_guard))
        .with_state(state)
}

/// For the desktop app: serve on a free port on this computer only, with no
/// output, so the VS Code extension and `ocadox mcp` find the app (in
/// .ocadox/serve.json) and use its engine instead of starting a second one.
pub async fn serve_local(engine: Arc<Engine>) -> Result<u16> {
    let token = random_token(24);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let info = engine.cfg.read().unwrap().state_dir().join("serve.json");
    if let Some(d) = info.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(&info, serde_json::to_string_pretty(&json!({"url": format!("http://127.0.0.1:{port}"), "port": port, "token": token, "pid": std::process::id(), "app": true})).unwrap_or_default());
    let state = AppState { engine, token, lan: false };
    tokio::spawn(async move {
        let _ = axum::serve(listener, router(state).into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
    });
    Ok(port)
}

/// `ocadox serve`: local only, or on your network with `lan`.
/// `bind`: listen only on this address (a VPS: its Tailscale address) instead
/// of every address (with `lan`) or 127.0.0.1.
pub async fn serve(engine: Arc<Engine>, port: u16, lan: bool, bind: Option<String>) -> Result<()> {
    let token = if lan { lan_token(&engine) } else { random_token(24) };
    let ws = engine.cfg.read().unwrap().workspace.clone();
    // Editors (the VS Code extension) find the server and token here.
    let info = engine.cfg.read().unwrap().state_dir().join("serve.json");
    let _ = std::fs::write(&info, serde_json::to_string_pretty(&json!({"url": format!("http://127.0.0.1:{port}"), "port": port, "token": token, "pid": std::process::id()})).unwrap_or_default());
    let state = AppState { engine, token: token.clone(), lan };
    let bind = bind.unwrap_or_else(|| if lan { "0.0.0.0".into() } else { "127.0.0.1".into() });
    let bind = bind.as_str();
    let listener = tokio::net::TcpListener::bind((bind, port)).await.map_err(|e| anyhow::anyhow!("Couldn't listen on {bind}:{port}: {e}"))?;
    println!("Ocadox is running in browser mode.\nOpen: http://127.0.0.1:{port}/?t={token}\nWorkspace: {ws}");
    if lan {
        match phone_link(port, &token) {
            Some(url) => {
                println!("\nOn your phone (same Wi-Fi or Tailscale), scan this with the Ocadox app or the camera, or open {url}\n{}", qr_text(&url));
                match tailscale_ip() {
                    Some(a) => println!("Away from home: http://{a}:{port}/?t={token} (Tailscale)"),
                    None => println!("To use it away from home, install Tailscale on this computer and your phone."),
                }
                println!("Anyone with this link can drive Ocadox, so keep it private. Delete .ocadox/lan-token to make a new one.");
            }
            None => println!("Couldn't find this machine's network address. Use its IP with port {port} and ?t={token}."),
        }
    }
    println!("Press Ctrl+C to stop.");
    axum::serve(listener, router(state).into_make_service_with_connect_info::<std::net::SocketAddr>()).await?;
    Ok(())
}

/// Phone access from inside a running app: serve on the network in the
/// background. Returns the address to open and a stop handle.
pub async fn start_lan(engine: Arc<Engine>, port: u16) -> Result<(String, tokio::task::AbortHandle)> {
    let token = lan_token(&engine);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.map_err(|e| anyhow::anyhow!("Couldn't listen on port {port}: {e}"))?;
    let url = phone_link(port, &token).unwrap_or_else(|| format!("http://this-computer:{port}/?t={token}"));
    let state = AppState { engine, token, lan: true };
    let h = tokio::spawn(async move {
        let _ = axum::serve(listener, router(state).into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
    });
    Ok((url, h.abort_handle()))
}

/// Block DNS rebinding: only answer to localhost names (or, in LAN mode, to
/// addresses on your own network).
async fn host_guard(State(s): State<AppState>, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let name = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host).to_lowercase();
    let bare = name.trim_matches(['[', ']']);
    let own = lan_ip().map(|ip| ip.to_string() == bare).unwrap_or(false) || tailscale_ip().map(|ip| ip.to_string() == bare).unwrap_or(false);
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

async fn api(State(s): State<AppState>, axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>, Path(method): Path<String>, headers: HeaderMap, body: Option<Json<Vec<Value>>>) -> Response {
    if headers.get("x-ocadox-token").and_then(|v| v.to_str().ok()) != Some(s.token.as_str()) {
        return (StatusCode::UNAUTHORIZED, Json(json!({"ok": false, "error": "Missing or wrong token. Open the URL printed in the terminal."}))).into_response();
    }
    if !API.contains(&method.as_str()) {
        return (StatusCode::NOT_FOUND, Json(json!({"ok": false, "error": format!("Unknown API method {method}")}))).into_response();
    }
    // The terminal runs anything you type, so only on this computer, not from a phone.
    if (method.starts_with("term") || method.starts_with("vps")) && !peer.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, Json(json!({"ok": false, "error": "The terminal and VPS setup only work on the computer Ocadox runs on."}))).into_response();
    }
    // Looking through this computer's folders, likewise.
    if matches!(method.as_str(), "folderBrowse" | "recentFolders") && !peer.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, Json(json!({"ok": false, "error": "You can change the project folder only on the computer Ocadox runs on."}))).into_response();
    }
    let args = body.map(|Json(a)| a).unwrap_or_default();
    match s.engine.call(&method, args).await {
        Ok(r) => Json(json!({"ok": true, "result": r})).into_response(),
        Err(e) => Json(json!({"ok": false, "error": e.to_string()})).into_response(),
    }
}

/// Where `ocadox node` listens and finds Ollama.
#[derive(Debug, Clone, Default)]
pub struct NodeOpts {
    /// Listen only on this address (a VPS: its Tailscale address), not on all of them.
    pub bind: Option<String>,
    /// Ollama's address, if it isn't on 127.0.0.1:11434 (ollama37 listening
    /// only on the Tailscale address, say). Tried after the usual places.
    pub ollama: Option<String>,
}

/// Find the Ollama on this machine: the given address, then 127.0.0.1, then
/// this machine's Tailscale address.
async fn find_ollama(http: &reqwest::Client, given: Option<&str>) -> (Option<String>, Option<Value>) {
    let mut tries: Vec<String> = given.map(|g| g.trim_end_matches('/').to_string()).into_iter().collect();
    tries.push("http://127.0.0.1:11434".into());
    if let Some(ts) = tailscale_ip() {
        tries.push(format!("http://{ts}:11434"));
    }
    for url in tries {
        if let Ok(r) = http.get(format!("{url}/api/tags")).send().await {
            if let Ok(v) = r.json::<Value>().await {
                return (Some(url), Some(v));
            }
        }
    }
    (None, None)
}

/// Other model servers on this machine (set up by gpu-node.sh): llama-swap
/// (llama.cpp models) on 8080 and vLLM on 8000, both speaking OpenAI's API.
/// Looked for on 127.0.0.1 and the Tailscale address.
async fn find_other_servers(http: &reqwest::Client) -> Vec<Value> {
    let mut hosts = vec!["127.0.0.1".to_string()];
    if let Some(ts) = tailscale_ip() {
        hosts.push(ts.to_string());
    }
    let mut out = vec![];
    for (kind, port) in [("swap", 8080u16), ("openai", 8000u16)] {
        for h in &hosts {
            let url = format!("http://{h}:{port}");
            let Ok(r) = http.get(format!("{url}/v1/models")).send().await else { continue };
            let Ok(v) = r.json::<Value>().await else { continue };
            let models: Vec<Value> = v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(|s| json!(s))).collect();
            out.push(json!({"kind": kind, "url": url, "port": port, "models": models}));
            break;
        }
    }
    out
}

/// `ocadox node`: run on another computer so your main Ocadox can see its GPU.
pub async fn node(port: u16, token_file: std::path::PathBuf, opts: NodeOpts) -> Result<()> {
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
            let ollama = opts.ollama.clone();
            move |headers: HeaderMap| async move {
                if headers.get("x-ocadox-token").and_then(|v| v.to_str().ok()) != Some(token.as_str()) {
                    return (StatusCode::UNAUTHORIZED, "Wrong token").into_response();
                }
                let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(2)).build().unwrap_or_default();
                let (ollama_url, tags) = find_ollama(&http, ollama.as_deref()).await;
                let models: Vec<Value> = tags.as_ref().and_then(|t| t["models"].as_array()).into_iter().flatten().filter_map(|m| m["name"].as_str().map(|s| json!(s))).collect();
                let servers = find_other_servers(&http).await;
                Json(json!({"hostname": hostname, "hw": monitor.last(), "ollama_up": tags.is_some(), "ollama_url": ollama_url, "ollama_models": models, "servers": servers})).into_response()
            }
        }),
    );
    let bind = opts.bind.clone().unwrap_or_else(|| "0.0.0.0".into());
    let listener = tokio::net::TcpListener::bind((bind.as_str(), port)).await.map_err(|e| anyhow::anyhow!("Couldn't listen on {bind}:{port}: {e}"))?;
    let ip = opts.bind.clone().filter(|b| b != "0.0.0.0").or_else(|| lan_ip().map(|i| i.to_string())).unwrap_or_else(|| "this-computer".into());
    println!("Ocadox node is running.\n\nOn your main computer, open Limits > Machines > Add a machine and enter:\n  Address: http://{ip}:{port}\n  Token:   {token}\n\nAlso let your main computer reach this machine's Ollama: start it with OLLAMA_HOST=0.0.0.0\n(on Windows: setx OLLAMA_HOST 0.0.0.0, then restart Ollama).\nPress Ctrl+C to stop.");
    axum::serve(listener, app).await?;
    Ok(())
}

/// `ocadox board-server`: a shared leaderboard anyone can host.
///   POST /submit        a submission from `ocadox bench share --send`
///   GET  /results.json  every model, per kind of work, median score
///   GET  /              the same as a page
/// Submissions are appended to `data` (one JSON per line).
pub fn board_router(data: std::path::PathBuf) -> Router {
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    let load = {
        let data = data.clone();
        move || -> Vec<Value> { std::fs::read_to_string(&data).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect() }
    };
    let load2 = load.clone();
    Router::new()
        .route(
            "/submit",
            post(move |body: axum::body::Bytes| {
                let data = data.clone();
                let lock = lock.clone();
                async move {
                    if body.len() > 64 * 1024 {
                        return (StatusCode::PAYLOAD_TOO_LARGE, Json(json!({"error": "too big"}))).into_response();
                    }
                    let mut v: Value = match serde_json::from_slice(&body) {
                        Ok(v) => v,
                        Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({"error": "not JSON"}))).into_response(),
                    };
                    if let Err(e) = crate::leaderboard::validate(&v) {
                        return (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()}))).into_response();
                    }
                    v["received"] = json!(crate::now_secs() as u64);
                    let _g = lock.lock().await;
                    use std::io::Write;
                    let ok = std::fs::OpenOptions::new().create(true).append(true).open(&data).and_then(|mut f| writeln!(f, "{v}"));
                    match ok {
                        Ok(_) => Json(json!({"ok": true, "rows": v["rows"].as_array().map(|r| r.len())})).into_response(),
                        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))).into_response(),
                    }
                }
            }),
        )
        .route("/results.json", get(move || async move { Json(json!({"results": crate::leaderboard::aggregate(&load())})) }))
        .route(
            "/",
            get(move || async move {
                let subs = load2();
                let rows = crate::leaderboard::aggregate(&subs);
                let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
                let mut body = String::new();
                let mut cat = String::new();
                for r in &rows {
                    let c = r["category"].as_str().unwrap_or("");
                    if c != cat {
                        if !cat.is_empty() {
                            body += "</tbody></table>";
                        }
                        cat = c.to_string();
                        body += &format!("<h2>{}</h2><table><thead><tr><th>Model</th><th>Median score</th><th>Runs</th><th>GPUs</th></tr></thead><tbody>", esc(c));
                    }
                    let gpus: Vec<String> = r["gpus"].as_array().into_iter().flatten().filter_map(|g| g.as_str().map(esc)).collect();
                    body += &format!("<tr><td>{}</td><td>{:.1}</td><td>{}</td><td>{}</td></tr>", esc(r["model"].as_str().unwrap_or("")), r["median"].as_f64().unwrap_or(0.0), r["runs"], gpus.join(", "));
                }
                if !cat.is_empty() {
                    body += "</tbody></table>";
                }
                if rows.is_empty() {
                    body = "<p>No results yet. Send some with <code>ocadox bench share --send</code>.</p>".into();
                }
                axum::response::Html(format!(
                    "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width'><title>Local model leaderboard</title>\
                     <style>body{{font:16px/1.5 system-ui,sans-serif;max-width:52rem;margin:2rem auto;padding:0 1rem;color:#1d1b16}}table{{border-collapse:collapse;width:100%}}th,td{{text-align:left;padding:.35rem .6rem;border-bottom:1px solid #ddd}}td:nth-child(2),td:nth-child(3){{font-variant-numeric:tabular-nums}}</style>\
                     <h1>Local model leaderboard</h1><p>Scores from <code>ocadox bench mine</code>: real tasks replayed on people's own machines. {} submissions.</p>{body}",
                    subs.len()
                ))
            }),
        )
}

pub async fn board_server(port: u16, data: std::path::PathBuf) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    println!("Leaderboard on http://0.0.0.0:{port}  (data: {})", data.display());
    axum::serve(listener, board_router(data)).await?;
    Ok(())
}

#[cfg(test)]
mod phone_link_tests {
    use super::*;

    #[test]
    fn the_phone_link_carries_the_token_and_tailscale_when_there() {
        let Some(url) = phone_link(7879, "tok123") else { return };
        assert!(url.starts_with("http://") && url.contains(":7879/?t=tok123"));
        match tailscale_ip() {
            Some(a) if !url.contains(&a.to_string()) => assert!(url.ends_with(&format!("&away={a}"))),
            _ => assert!(!url.contains("&away=")),
        }
    }
}
