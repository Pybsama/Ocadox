//! A real browser Ocadox can drive: open a page, click, type, press keys, read
//! text and console errors, take screenshots. It talks to a headless Chrome,
//! Chromium or Edge over the DevTools protocol, so pages run their scripts
//! for real.
//!
//! Models use it through the `browser` tool. The vision check uses it to
//! click through the flows you describe in `look.flows` and screenshot each
//! stage, and to pass console errors to the reviewer.
//!
//! Only local pages: files in the project, localhost and 127.0.0.1.

use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub struct Session {
    ws: Ws,
    next: u64,
    child: tokio::process::Child,
    profile: PathBuf,
    root: String,
    /// Console errors, uncaught exceptions and failed loads, as they happen.
    pub errors: Vec<String>,
    loaded: bool,
}

/// Turn a page reference into a URL: project files become file:// URLs;
/// only localhost web addresses are allowed.
pub fn resolve_url(root: &str, page: &str) -> Result<String> {
    let p = page.trim();
    if p.starts_with("http://") || p.starts_with("https://") {
        let host = p.split("://").nth(1).unwrap_or("").split(['/', ':', '?']).next().unwrap_or("");
        if !["localhost", "127.0.0.1", "[::1]"].contains(&host) {
            bail!("The browser only opens local pages (project files, localhost, 127.0.0.1).");
        }
        return Ok(p.to_string());
    }
    if p.starts_with("file://") {
        bail!("Give the file's path in the project instead of a file:// URL.");
    }
    let (file, frag) = p.split_once(['?', '#']).map(|(a, _)| (a, &p[a.len()..])).unwrap_or((p, ""));
    let full = crate::tools::resolve(root, file).map_err(|e| anyhow!(e))?;
    if !full.is_file() {
        bail!("There's no file {file} in the project.");
    }
    let s = full.to_string_lossy().replace('\\', "/");
    Ok(if s.starts_with('/') { format!("file://{s}{frag}") } else { format!("file:///{s}{frag}") })
}

impl Session {
    /// Start a headless browser with a fresh profile.
    pub async fn start(browser: &str, root: &str, width: u32, height: u32) -> Result<Session> {
        let profile = std::env::temp_dir().join(format!("ocadox-cdp-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&profile)?;
        let mut cmd = tokio::process::Command::new(browser);
        crate::proc::no_window(&mut cmd);
        cmd.args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--hide-scrollbars",
            // Pages that animate or record (process videos) run at full speed.
            "--disable-background-timer-throttling",
            "--disable-renderer-backgrounding",
            "--disable-backgrounding-occluded-windows",
            "--autoplay-policy=no-user-gesture-required",
            "--remote-debugging-port=0",
            &format!("--user-data-dir={}", profile.display()),
            &format!("--window-size={width},{height}"),
            "about:blank",
        ]);
        if cfg!(unix) && std::env::var("USER").map(|u| u == "root").unwrap_or(false) {
            cmd.arg("--no-sandbox");
        }
        cmd.stdout(Stdio::null()).stderr(Stdio::null()).stdin(Stdio::null()).kill_on_drop(true);
        let child = cmd.spawn().map_err(|e| anyhow!("Couldn't start the browser ({browser}): {e}"))?;
        // Chrome writes its debugging port to DevToolsActivePort once it's ready.
        let port_file = profile.join("DevToolsActivePort");
        let start = Instant::now();
        let port = loop {
            if let Some(p) = std::fs::read_to_string(&port_file).ok().and_then(|t| t.lines().next().and_then(|l| l.trim().parse::<u16>().ok())) {
                break p;
            }
            if start.elapsed() > Duration::from_secs(20) {
                bail!("The browser didn't start its debugging port in time.");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let list: Value = reqwest::Client::new().get(format!("http://127.0.0.1:{port}/json/list")).timeout(Duration::from_secs(5)).send().await?.json().await?;
        let url = list
            .as_array()
            .and_then(|a| a.iter().find(|t| t["type"] == "page"))
            .and_then(|t| t["webSocketDebuggerUrl"].as_str())
            .ok_or_else(|| anyhow!("The browser has no page to drive."))?
            .to_string();
        let (ws, _) = tokio_tungstenite::connect_async(&url).await.map_err(|e| anyhow!("Couldn't connect to the browser: {e}"))?;
        let mut s = Session { ws, next: 0, child, profile, root: root.to_string(), errors: vec![], loaded: false };
        for m in ["Page.enable", "Runtime.enable", "Log.enable"] {
            s.send(m, json!({})).await?;
        }
        s.send("Emulation.setDeviceMetricsOverride", json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": false})).await?;
        Ok(s)
    }

    fn note_event(&mut self, j: &Value) {
        match j["method"].as_str() {
            Some("Runtime.exceptionThrown") => {
                let d = &j["params"]["exceptionDetails"];
                let text = d["exception"]["description"].as_str().or_else(|| d["text"].as_str()).unwrap_or("Uncaught error");
                self.errors.push(format!("Uncaught: {}", text.lines().next().unwrap_or(text)));
            }
            Some("Runtime.consoleAPICalled") if j["params"]["type"] == "error" => {
                let args: Vec<String> = j["params"]["args"].as_array().into_iter().flatten().map(|a| a["value"].as_str().map(String::from).unwrap_or_else(|| a["description"].as_str().unwrap_or("").to_string())).collect();
                self.errors.push(format!("console.error: {}", args.join(" ")));
            }
            Some("Log.entryAdded") if j["params"]["entry"]["level"] == "error" => {
                let e = &j["params"]["entry"];
                self.errors.push(format!("{} {}", e["text"].as_str().unwrap_or(""), e["url"].as_str().unwrap_or("")).trim().to_string());
            }
            Some("Page.loadEventFired") => self.loaded = true,
            _ => {}
        }
    }

    /// One DevTools call. Events that arrive meanwhile are recorded.
    pub async fn send(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        self.ws.send(Message::Text(json!({"id": id, "method": method, "params": params}).to_string().into())).await?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let msg = tokio::time::timeout(left, self.ws.next()).await.map_err(|_| anyhow!("The browser didn't answer {method} in time."))?;
            let Some(msg) = msg else { bail!("The browser closed.") };
            let Ok(Message::Text(t)) = msg else { continue };
            let Ok(j) = serde_json::from_str::<Value>(t.as_str()) else { continue };
            if j["id"].as_u64() == Some(id) {
                if let Some(e) = j.get("error") {
                    bail!("{method}: {}", e["message"].as_str().unwrap_or("failed"));
                }
                return Ok(j["result"].clone());
            }
            self.note_event(&j);
        }
    }

    /// Let events arrive for a while (after a click, while a page settles).
    async fn drain(&mut self, ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms);
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match tokio::time::timeout(left, self.ws.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => {
                    if let Ok(j) = serde_json::from_str::<Value>(t.as_str()) {
                        self.note_event(&j);
                    }
                }
                Ok(Some(_)) => {}
                _ => break,
            }
        }
    }

    pub async fn open(&mut self, page: &str) -> Result<String> {
        let url = resolve_url(&self.root, page)?;
        self.navigate(&url).await?;
        Ok(url)
    }

    /// Go to an already-checked URL and wait for it to load.
    pub async fn navigate(&mut self, url: &str) -> Result<()> {
        let page = url;
        self.loaded = false;
        let r = self.send("Page.navigate", json!({"url": url})).await?;
        if let Some(e) = r["errorText"].as_str() {
            bail!("Couldn't open {page}: {e}");
        }
        let start = Instant::now();
        while !self.loaded && start.elapsed() < Duration::from_secs(15) {
            self.drain(200).await;
        }
        self.drain(400).await;
        Ok(())
    }

    pub async fn eval(&mut self, js: &str) -> Result<Value> {
        let r = self.send("Runtime.evaluate", json!({"expression": js, "returnByValue": true, "awaitPromise": true})).await?;
        if let Some(e) = r.get("exceptionDetails") {
            bail!("{}", e["exception"]["description"].as_str().or_else(|| e["text"].as_str()).unwrap_or("Script error"));
        }
        Ok(r["result"]["value"].clone())
    }

    fn sel(s: &str) -> String {
        serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
    }

    /// Click the element's center like a mouse would.
    pub async fn click(&mut self, selector: &str) -> Result<()> {
        let r = self
            .eval(&format!(
                "(() => {{ const el = document.querySelector({s}); if (!el) return null; el.scrollIntoView({{block: 'center'}}); const r = el.getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2, r.width * r.height]; }})()",
                s = Self::sel(selector)
            ))
            .await?;
        let Some(a) = r.as_array() else { bail!("Nothing on the page matches {selector}.") };
        let (x, y, area) = (a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0), a[2].as_f64().unwrap_or(0.0));
        if area <= 0.0 {
            self.eval(&format!("document.querySelector({}).click()", Self::sel(selector))).await?;
        } else {
            for t in ["mouseMoved", "mousePressed", "mouseReleased"] {
                self.send("Input.dispatchMouseEvent", json!({"type": t, "x": x, "y": y, "button": "left", "clickCount": 1})).await?;
            }
        }
        self.drain(500).await;
        Ok(())
    }

    pub async fn type_text(&mut self, selector: &str, text: &str) -> Result<()> {
        let ok = self.eval(&format!("(() => {{ const el = document.querySelector({}); if (!el) return false; el.focus(); if ('value' in el) el.value = ''; return true; }})()", Self::sel(selector))).await?;
        if ok != json!(true) {
            bail!("Nothing on the page matches {selector}.");
        }
        self.send("Input.insertText", json!({"text": text})).await?;
        self.drain(200).await;
        Ok(())
    }

    pub async fn press(&mut self, key: &str) -> Result<()> {
        let (code, vk) = match key {
            "Enter" => ("Enter", 13),
            "Tab" => ("Tab", 9),
            "Escape" => ("Escape", 27),
            "Backspace" => ("Backspace", 8),
            "ArrowDown" => ("ArrowDown", 40),
            "ArrowUp" => ("ArrowUp", 38),
            "ArrowLeft" => ("ArrowLeft", 37),
            "ArrowRight" => ("ArrowRight", 39),
            " " | "Space" => ("Space", 32),
            _ => bail!("Unknown key {key}. Use Enter, Tab, Escape, Backspace, Space or an arrow key."),
        };
        let text = match code {
            "Enter" => "\r",
            "Space" => " ",
            _ => "",
        };
        self.send("Input.dispatchKeyEvent", json!({"type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk, "text": text})).await?;
        self.send("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk})).await?;
        self.drain(400).await;
        Ok(())
    }

    pub async fn wait_for(&mut self, selector: &str, ms: u64) -> Result<()> {
        let until = Instant::now() + Duration::from_millis(ms.min(15_000));
        loop {
            if self.eval(&format!("!!document.querySelector({})", Self::sel(selector))).await? == json!(true) {
                return Ok(());
            }
            if Instant::now() > until {
                bail!("{selector} didn't appear within {ms} ms.");
            }
            self.drain(150).await;
        }
    }

    pub async fn text(&mut self, selector: &str) -> Result<String> {
        let v = self.eval(&format!("(() => {{ const el = document.querySelector({}); return el ? el.innerText : null; }})()", Self::sel(if selector.is_empty() { "body" } else { selector }))).await?;
        v.as_str().map(String::from).ok_or_else(|| anyhow!("Nothing on the page matches {selector}."))
    }

    pub async fn screenshot(&mut self) -> Result<Vec<u8>> {
        let r = self.send("Page.captureScreenshot", json!({"format": "png"})).await?;
        let b64 = r["data"].as_str().ok_or_else(|| anyhow!("The browser returned no screenshot."))?;
        Ok(base64::engine::general_purpose::STANDARD.decode(b64)?)
    }

    pub async fn resize(&mut self, width: u32, height: u32, mobile: bool) -> Result<()> {
        self.send("Emulation.setDeviceMetricsOverride", json!({"width": width, "height": height, "deviceScaleFactor": if mobile { 2 } else { 1 }, "mobile": mobile})).await?;
        self.drain(300).await;
        Ok(())
    }

    pub async fn close(mut self) {
        let _ = self.send("Browser.close", json!({})).await;
        let _ = self.child.kill().await;
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

/// One step of a flow. Written as small JSON objects:
///   {"open": "index.html"}  {"click": "#signup"}  {"type": ["#email", "a@b.c"]}
///   {"press": "Enter"}  {"wait": 500}  {"wait_for": ".done"}  {"text": "main"}
///   {"eval": "document.title"}  {"shot": "after signing up"}
pub enum Action {
    Open(String),
    Click(String),
    Type(String, String),
    Press(String),
    Wait(u64),
    WaitFor(String),
    Text(String),
    Eval(String),
    Shot(String),
}

pub fn parse_action(v: &Value) -> Result<Action> {
    let o = v.as_object().filter(|o| o.len() == 1).ok_or_else(|| anyhow!("Each action is one key, like {{\"click\": \"#save\"}}."))?;
    let (k, a) = o.iter().next().unwrap();
    let s = || a.as_str().map(String::from).ok_or_else(|| anyhow!("{k} takes text."));
    Ok(match k.as_str() {
        "open" => Action::Open(s()?),
        "click" => Action::Click(s()?),
        "type" => {
            let arr = a.as_array().filter(|x| x.len() == 2).ok_or_else(|| anyhow!("type takes [selector, text]."))?;
            Action::Type(arr[0].as_str().unwrap_or("").into(), arr[1].as_str().unwrap_or("").into())
        }
        "press" => Action::Press(s()?),
        "wait" => Action::Wait(a.as_u64().unwrap_or(500).min(10_000)),
        "wait_for" => Action::WaitFor(s()?),
        "text" => Action::Text(a.as_str().unwrap_or("body").into()),
        "eval" => Action::Eval(s()?),
        "shot" | "screenshot" => Action::Shot(a.as_str().unwrap_or("screenshot").into()),
        _ => bail!("Unknown browser action {k}. Use open, click, type, press, wait, wait_for, text, eval or shot."),
    })
}

/// What running a list of actions produced.
pub struct Outcome {
    pub log: Vec<String>,
    pub shots: Vec<(String, Vec<u8>)>,
    pub errors: Vec<String>,
    pub failed: bool,
}

/// Run actions in order, stopping at the first that fails.
pub async fn run_actions(s: &mut Session, actions: &[Value]) -> Outcome {
    let mut log = vec![];
    let mut shots = vec![];
    let mut failed = false;
    for v in actions {
        let r: Result<String> = async {
            Ok(match parse_action(v)? {
                Action::Open(p) => {
                    s.open(&p).await?;
                    let title = s.eval("document.title").await.unwrap_or(Value::Null);
                    format!("opened {p} (title: {})", title.as_str().unwrap_or(""))
                }
                Action::Click(sel) => {
                    s.click(&sel).await?;
                    format!("clicked {sel}")
                }
                Action::Type(sel, t) => {
                    s.type_text(&sel, &t).await?;
                    format!("typed into {sel}")
                }
                Action::Press(k) => {
                    s.press(&k).await?;
                    format!("pressed {k}")
                }
                Action::Wait(ms) => {
                    s.drain(ms).await;
                    format!("waited {ms} ms")
                }
                Action::WaitFor(sel) => {
                    s.wait_for(&sel, 8000).await?;
                    format!("{sel} appeared")
                }
                Action::Text(sel) => {
                    let t = s.text(&sel).await?;
                    format!("text of {sel}: {}", t.chars().take(1500).collect::<String>())
                }
                Action::Eval(js) => format!("{js} = {}", s.eval(&js).await?),
                Action::Shot(label) => {
                    shots.push((label.clone(), s.screenshot().await?));
                    format!("took a screenshot: {label}")
                }
            })
        }
        .await;
        match r {
            Ok(l) => log.push(l),
            Err(e) => {
                log.push(format!("failed: {e}"));
                failed = true;
                break;
            }
        }
    }
    Outcome { log, shots, errors: s.errors.clone(), failed }
}

/// The `browser` tool for models.
pub async fn tool(browser: Option<String>, root: &str, args: &serde_json::Map<String, Value>) -> Result<String> {
    let Some(b) = browser else { bail!("No Chrome, Chromium or Edge is installed, so there's no browser to use.") };
    let actions = match args.get("actions").and_then(Value::as_array) {
        Some(a) if !a.is_empty() => a.clone(),
        _ => bail!("Give a list of actions, starting with {{\"open\": \"path/to/page.html\"}}."),
    };
    if actions.len() > 25 {
        bail!("At most 25 actions per call.");
    }
    let mut s = Session::start(&b, root, 1280, 800).await?;
    let mut out = run_actions(&mut s, &actions).await;
    let body = s.text("body").await.unwrap_or_default();
    s.close().await;
    out.log.push(format!("page text now: {}", body.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(1200).collect::<String>()));
    out.log.push(if out.errors.is_empty() { "no console errors".into() } else { format!("console errors:\n- {}", out.errors.join("\n- ")) });
    Ok(out.log.join("\n"))
}

pub fn browser_path(engine: &crate::engine::Engine) -> Option<String> {
    crate::look::find_browser(&engine.cfg.read().unwrap().look)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_actions() {
        assert!(resolve_url("/tmp", "https://example.com").is_err());
        assert_eq!(resolve_url("/tmp", "http://localhost:5173/x").unwrap(), "http://localhost:5173/x");
        assert!(matches!(parse_action(&json!({"type": ["#a", "b"]})).unwrap(), Action::Type(_, _)));
        assert!(parse_action(&json!({"fly": 1})).is_err());
    }
}
