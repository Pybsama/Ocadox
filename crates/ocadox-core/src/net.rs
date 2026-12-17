//! Local only, and offline mode.
//!
//! Ocadox only uses models on your own machines, always: a model server must be
//! on this computer or your own network (localhost, the private address
//! ranges, *.local, *.lan and Tailscale's 100.64.0.0/10). A cloud API is
//! refused when the config loads and again on every request.
//!
//! Offline mode goes further, for everything else. With `"offline": true`:
//!   - GitHub features are off
//!   - agent commands run with networking turned off where the sandbox can
//!     enforce it (bubblewrap or Docker); the report says when it can't
//!   - every connection Ocadox itself makes is logged by host, so the report
//!     lists exactly where traffic went this session
//!
//! The browser tool only ever opens local pages, offline or not.

use crate::engine::Engine;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Mutex;

static LOG: Mutex<Option<BTreeMap<String, (u64, String)>>> = Mutex::new(None);
/// One engine's offline switch, shared with its backends.
pub type Switch = std::sync::Arc<std::sync::atomic::AtomicBool>;

/// Refuse a connection outside your network while offline; log the rest.
pub fn check(offline: bool, url: &str, what: &str) -> anyhow::Result<()> {
    if offline && !is_local(&host_of(url)) {
        record(url, &format!("{what} (blocked)"));
        anyhow::bail!("Offline mode is on, so Ocadox won't connect to {}. Turn it off in Limits to use this.", host_of(url));
    }
    record(url, what);
    Ok(())
}

pub fn host_of(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let hostport = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = if let Some(h) = hostport.strip_prefix('[') { h.split(']').next().unwrap_or("") } else { hostport.rsplit_once(':').map(|(h, _)| h).unwrap_or(hostport) };
    host.to_lowercase()
}

/// Is this host on your own machine or network?
pub fn is_local(host: &str) -> bool {
    if host.is_empty() || host == "localhost" || host.ends_with(".local") || host.ends_with(".localhost") || host.ends_with(".lan") || host.ends_with(".home.arpa") || host.ends_with(".ts.net") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            let o = ip.octets();
            ip.is_loopback() || ip.is_private() || ip.is_link_local() || (o[0] == 100 && (64..128).contains(&o[1]))
        }
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00 || (ip.segments()[0] & 0xffc0) == 0xfe80,
        Err(_) => !host.contains('.'),
    }
}

/// Every model request goes through this: only servers on your own machines.
pub fn model_server(url: &str, offline: bool) -> anyhow::Result<()> {
    if !is_local(&host_of(url)) {
        record(url, "model server (refused: not local)");
        anyhow::bail!("{}", not_local(url));
    }
    check(offline, url, "model server")
}

pub fn not_local(url: &str) -> String {
    format!("Ocadox only uses models on your own machines, and {} isn't one. Point this backend at a model server on this computer or your home network.", host_of(url))
}

/// Note a connection Ocadox made (or refused).
pub fn record(url: &str, what: &str) {
    let host = host_of(url);
    let mut g = LOG.lock().unwrap();
    let m = g.get_or_insert_with(BTreeMap::new);
    let e = m.entry(host).or_insert((0, what.to_string()));
    e.0 += 1;
}

/// Would offline mode allow this URL?
pub fn allowed(engine_offline: bool, url: &str) -> bool {
    !engine_offline || is_local(&host_of(url))
}

/// What the app shows: settings that keep traffic local, and where traffic went.
pub fn report(engine: &Engine) -> Value {
    let cfg = engine.cfg.read().unwrap().clone();
    let backends: Vec<Value> = cfg
        .backends
        .iter()
        .map(|b| {
            let host = host_of(&b.url);
            json!({"id": b.id, "url": b.url, "local": b.kind == "mock" || is_local(&host), "blocked": b.kind != "mock" && !is_local(&host)})
        })
        .collect();
    let enforced = matches!(cfg.sandbox.mode.as_str(), "bwrap" | "seatbelt" | "docker") && !cfg.sandbox.network;
    let log = LOG.lock().unwrap().clone().unwrap_or_default();
    let traffic: Vec<Value> = log.iter().map(|(h, (n, what))| json!({"host": h, "count": n, "what": what, "local": is_local(h)})).collect();
    let mut warnings = vec![];
    if !enforced {
        warnings.push(if cfg.sandbox.network {
            "Agent commands are allowed network access (sandbox.network is on).".to_string()
        } else {
            "Agent commands run without a network-isolating sandbox here, so they could reach the internet. Set sandbox.mode to \"bwrap\" (Linux), \"seatbelt\" (macOS) or \"docker\" to enforce it.".to_string()
        });
    }
    if !cfg.mcp.is_empty() {
        warnings.push(format!("{} MCP server(s) run as their own programs; Ocadox can't see their traffic.", cfg.mcp.len()));
    }
    if backends.iter().any(|b| b["local"] == false && b["blocked"] == false) {
        warnings.push("Some model backends are outside your network.".into());
    }
    json!({
        "offline": cfg.offline,
        "backends": backends,
        "commands_isolated": enforced,
        "github": if cfg.offline { "off" } else { "allowed" },
        "traffic": traffic,
        "all_local": traffic.iter().all(|t| t["local"] == true) && backends.iter().all(|b| b["local"] == true || b["blocked"] == true),
        "warnings": warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_hosts() {
        for h in ["localhost", "127.0.0.1", "192.168.1.20", "10.0.0.5", "172.20.1.1", "100.101.1.2", "gpu-box.local", "gpubox", "::1"] {
            assert!(is_local(h), "{h}");
        }
        for h in ["api.openai.com", "8.8.8.8", "172.32.0.1", "github.com"] {
            assert!(!is_local(h), "{h}");
        }
        assert_eq!(host_of("http://[::1]:8080/v1"), "::1");
        assert_eq!(host_of("https://api.example.com:443/x"), "api.example.com");
    }
}
