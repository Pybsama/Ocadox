//! Signing in to hosted MCP servers that use a browser sign-in (OAuth), as
//! the MCP spec describes: Ocadox finds the service's sign-in server from the
//! MCP server's metadata, registers itself as an app, opens your browser to
//! sign in, catches the answer on a private local port, and keeps the tokens
//! in ~/.ocadox/secrets.json, renewing them when they run out.
//!
//! Only the sign-in and that app's data go online; your models stay local.

use crate::engine::Engine;
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use sha2::Digest;
use std::time::Duration;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn random(n: usize) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    (0..n).map(|_| A[rand::random::<u32>() as usize % A.len()] as char).collect()
}

fn key(name: &str) -> String {
    format!("OAUTH_{}", name.to_uppercase().replace(['-', ' '], "_"))
}

fn origin(url: &reqwest::Url) -> String {
    url.origin().ascii_serialization()
}

fn now() -> f64 {
    crate::now_secs()
}

/// Open a web address in the person's browser.
pub fn open_browser(url: &str) {
    // Tests follow the sign-in themselves.
    if std::env::var_os("OCADOX_OAUTH_FOLLOW").is_some() {
        let u = url.to_string();
        tokio::spawn(async move {
            let _ = reqwest::Client::new().get(u).send().await;
        });
        return;
    }
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    crate::proc::no_window_std(&mut cmd);
    let _ = cmd.spawn();
}

async fn get_json(http: &reqwest::Client, url: &str) -> Option<Value> {
    let r = http.get(url).header("MCP-Protocol-Version", "2025-06-18").send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    r.json().await.ok()
}

/// The service's sign-in details for an MCP server address.
async fn discover(http: &reqwest::Client, mcp_url: &str) -> Result<(Value, String, Vec<String>)> {
    let u = reqwest::Url::parse(mcp_url)?;
    // 1. The MCP server says where its metadata is when it turns us away.
    let probe = http
        .post(mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "ocadox", "version": env!("CARGO_PKG_VERSION")}}}))
        .send()
        .await?;
    let hinted = probe.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).and_then(|h| h.split("resource_metadata=\"").nth(1)).and_then(|r| r.split('"').next()).map(String::from);
    let path = u.path().trim_end_matches('/');
    let mut tries = vec![];
    if let Some(h) = hinted {
        tries.push(h);
    }
    tries.push(format!("{}/.well-known/oauth-protected-resource{path}", origin(&u)));
    tries.push(format!("{}/.well-known/oauth-protected-resource", origin(&u)));
    let mut prm = None;
    for t in &tries {
        if let Some(v) = get_json(http, t).await {
            prm = Some(v);
            break;
        }
    }
    let (issuer, resource, scopes) = match &prm {
        Some(p) => (
            p["authorization_servers"][0].as_str().map(String::from).unwrap_or_else(|| origin(&u)),
            p["resource"].as_str().unwrap_or(mcp_url).to_string(),
            p["scopes_supported"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default(),
        ),
        None => (origin(&u), mcp_url.to_string(), vec![]),
    };
    // 2. The sign-in server's own metadata.
    let iu = reqwest::Url::parse(&issuer)?;
    let ipath = iu.path().trim_end_matches('/');
    let mut meta = None;
    for t in [
        format!("{}/.well-known/oauth-authorization-server{ipath}", origin(&iu)),
        format!("{}/.well-known/openid-configuration{ipath}", origin(&iu)),
        format!("{}{ipath}/.well-known/openid-configuration", origin(&iu)),
        format!("{}/.well-known/oauth-authorization-server", origin(&iu)),
    ] {
        if let Some(v) = get_json(http, &t).await {
            meta = Some(v);
            break;
        }
    }
    let meta = meta.ok_or_else(|| anyhow!("{mcp_url} doesn't say how to sign in. If the service gives out tokens, connect with --token instead."))?;
    if meta["authorization_endpoint"].as_str().is_none() || meta["token_endpoint"].as_str().is_none() {
        bail!("The sign-in server for {mcp_url} is missing its sign-in or token address.");
    }
    Ok((meta, resource, scopes))
}

/// Sign in to a hosted MCP server in the browser and keep the tokens for `name`.
pub async fn login(engine: &Engine, name: &str, mcp_url: &str) -> Result<()> {
    let offline = engine.offline.load(std::sync::atomic::Ordering::SeqCst);
    crate::net::check(offline, mcp_url, "signing in to hosted MCP servers")?;
    let http = reqwest::Client::builder().timeout(Duration::from_secs(30)).build()?;
    let (meta, resource, scopes) = discover(&http, mcp_url).await?;
    // Where the browser comes back to.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let redirect = format!("http://127.0.0.1:{}/callback", listener.local_addr()?.port());
    // Register Ocadox as an app with the service.
    let (client_id, client_secret) = match meta["registration_endpoint"].as_str() {
        Some(reg) => {
            let r: Value = http
                .post(reg)
                .json(&json!({"client_name": "Ocadox", "redirect_uris": [redirect], "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"], "token_endpoint_auth_method": "none"}))
                .send()
                .await?
                .error_for_status()
                .map_err(|e| anyhow!("The service wouldn't register Ocadox: {e}"))?
                .json()
                .await?;
            (r["client_id"].as_str().unwrap_or("").to_string(), r["client_secret"].as_str().map(String::from))
        }
        None => bail!("{name}'s sign-in doesn't let new apps register themselves. If the service gives out tokens, connect with --token instead."),
    };
    if client_id.is_empty() {
        bail!("The service didn't give Ocadox an app id.");
    }
    let verifier = random(64);
    let challenge = b64(&sha2::Sha256::digest(verifier.as_bytes()));
    let state = random(24);
    let mut auth = reqwest::Url::parse(meta["authorization_endpoint"].as_str().unwrap_or(""))?;
    {
        let mut q = auth.query_pairs_mut();
        q.append_pair("response_type", "code").append_pair("client_id", &client_id).append_pair("redirect_uri", &redirect).append_pair("code_challenge", &challenge).append_pair("code_challenge_method", "S256").append_pair("state", &state).append_pair("resource", &resource);
        if !scopes.is_empty() {
            q.append_pair("scope", &scopes.join(" "));
        }
    }
    engine.bus.emit(json!({"type": "oauth", "name": name, "url": auth.as_str()}));
    engine.bus.log("info", format!("Sign in to {name} in your browser. If it didn't open: {auth}"));
    open_browser(auth.as_str());
    // Wait for the browser to come back with the code.
    let code = tokio::time::timeout(Duration::from_secs(300), async {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let (mut c, _) = listener.accept().await?;
            let mut buf = vec![0u8; 8192];
            let n = c.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let target = req.split_whitespace().nth(1).unwrap_or("").to_string();
            if !target.starts_with("/callback") {
                let _ = c.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await;
                continue;
            }
            let u = reqwest::Url::parse(&format!("http://x{target}"))?;
            let get = |k: &str| u.query_pairs().find(|(a, _)| a == k).map(|(_, v)| v.to_string());
            let (ok, page) = match (get("code"), get("state"), get("error")) {
                (Some(code), Some(s), _) if s == state => (Some(code), "Signed in. You can close this tab and go back to Ocadox."),
                (_, _, Some(_)) => (None, "Sign-in was cancelled or refused. You can close this tab."),
                _ => (None, "That sign-in didn't match. Try again from Ocadox."),
            };
            let html = format!("<!doctype html><meta charset=utf-8><title>Ocadox</title><body style=\"font:16px system-ui;padding:3rem\">{page}</body>");
            let _ = c.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{html}", html.len()).as_bytes()).await;
            return match ok {
                Some(code) => Ok::<String, anyhow::Error>(code),
                None => bail!("Sign-in to {name} didn't finish."),
            };
        }
    })
    .await
    .map_err(|_| anyhow!("Ocadox waited five minutes for the sign-in to {name}. Try again."))??;
    let token_endpoint = meta["token_endpoint"].as_str().unwrap_or("").to_string();
    let mut form = vec![("grant_type", "authorization_code".to_string()), ("code", code), ("redirect_uri", redirect), ("client_id", client_id.clone()), ("code_verifier", verifier), ("resource", resource.clone())];
    if let Some(s) = &client_secret {
        form.push(("client_secret", s.clone()));
    }
    let t: Value = http.post(&token_endpoint).form(&form).send().await?.error_for_status().map_err(|e| anyhow!("The service wouldn't give Ocadox a token: {e}"))?.json().await?;
    save(name, &t, &token_endpoint, &client_id, client_secret.as_deref(), &resource)?;
    Ok(())
}

fn save(name: &str, t: &Value, token_endpoint: &str, client_id: &str, client_secret: Option<&str>, resource: &str) -> Result<()> {
    let access = t["access_token"].as_str().ok_or_else(|| anyhow!("The service's answer had no token."))?;
    let prev = load(name);
    let rec = json!({
        "access_token": access,
        // Some services only send a refresh token the first time.
        "refresh_token": t["refresh_token"].as_str().or(prev.as_ref().and_then(|p| p["refresh_token"].as_str())),
        "expires_at": t["expires_in"].as_f64().map(|s| now() + s),
        "token_endpoint": token_endpoint, "client_id": client_id, "client_secret": client_secret, "resource": resource,
    });
    crate::connections::save_secret(&key(name), &rec.to_string())
}

fn load(name: &str) -> Option<Value> {
    serde_json::from_str(&crate::connections::resolve(&format!("secret:{}", key(name)))).ok()
}

pub fn signed_in(name: &str) -> bool {
    load(name).is_some()
}

/// A current token for `name`, renewed first if it's about to run out
/// (or `force`, after the server turned the old one down).
pub async fn token(name: &str, force: bool) -> Result<String> {
    let rec = load(name).ok_or_else(|| anyhow!("Ocadox isn't signed in to {name}. Sign in: ocadox connect login {name}"))?;
    let fresh = rec["expires_at"].as_f64().is_none_or(|e| e - 60.0 > now());
    if fresh && !force {
        return Ok(rec["access_token"].as_str().unwrap_or("").to_string());
    }
    let refresh = rec["refresh_token"].as_str().ok_or_else(|| anyhow!("{name}'s sign-in ran out. Sign in again: ocadox connect login {name}"))?;
    let mut form = vec![("grant_type", "refresh_token".to_string()), ("refresh_token", refresh.to_string()), ("client_id", rec["client_id"].as_str().unwrap_or("").to_string()), ("resource", rec["resource"].as_str().unwrap_or("").to_string())];
    if let Some(s) = rec["client_secret"].as_str() {
        form.push(("client_secret", s.to_string()));
    }
    let endpoint = rec["token_endpoint"].as_str().unwrap_or("").to_string();
    let t: Value = reqwest::Client::new()
        .post(&endpoint)
        .form(&form)
        .timeout(Duration::from_secs(30))
        .send()
        .await?
        .error_for_status()
        .map_err(|_| anyhow!("{name}'s sign-in ran out. Sign in again: ocadox connect login {name}"))?
        .json()
        .await?;
    save(name, &t, &endpoint, rec["client_id"].as_str().unwrap_or(""), rec["client_secret"].as_str(), rec["resource"].as_str().unwrap_or(""))?;
    Ok(t["access_token"].as_str().unwrap_or("").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_the_s256_of_the_verifier() {
        // SHA-256 of "abc", base64url without padding.
        assert_eq!(b64(&sha2::Sha256::digest(b"abc")), "ungWv48Bz-pBQUDeXa4iI7ADYaOWF3qctBD_YfIAFa0");
        assert_eq!(random(64).len(), 64);
    }
}
