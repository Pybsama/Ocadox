//! Your own art engine, painting for agents: no AI.
//!
//! Point `art.app` at your copy of Kenneth York's Art (its index.php, or the
//! folder it's in). Ocadox reads the painting page out of it, runs it in its
//! headless browser on this computer and calls the engine directly:
//! `render(seed, style)` for a painting, `usePhoto` for Paint my photo, and
//! the process-video player for a video of the painting being made. Nothing
//! of the app is copied into Ocadox, and nothing is sent to your server.

use crate::engine::Engine;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtSpec {
    /// Your Kenneth York's Art index.php, or the folder it's in.
    pub app: String,
}

fn app_file(engine: &Engine) -> Option<PathBuf> {
    let a = engine.cfg.read().unwrap().art.app.clone();
    if a.is_empty() {
        return None;
    }
    let p = PathBuf::from(&a);
    let p = if p.is_dir() { p.join("index.php") } else { p };
    p.is_file().then_some(p)
}

/// Can agents paint? (The app is found, and there's a browser to run it in.)
pub fn available(engine: &Engine) -> bool {
    app_file(engine).is_some() && crate::browser::browser_path(engine).is_some()
}

/// The painting page, without the app's server parts. The sign-in, gallery and
/// selling features stay off (they need your server); painting doesn't.
pub fn extract(php: &str) -> Result<String> {
    let start = php.find("function serve_app(").ok_or_else(|| anyhow!("This doesn't look like Kenneth York's Art: no painting page in it."))?;
    let open = php[start..].find("?>").map(|i| start + i + 2).ok_or_else(|| anyhow!("Couldn't find where the painting page starts."))?;
    let end = php.rfind("<?php }").filter(|e| *e > open).ok_or_else(|| anyhow!("Couldn't find where the painting page ends."))?;
    let page = regex::Regex::new(r"(?s)<\?=.*?\?>").unwrap().replace_all(&php[open..end], "null").to_string();
    if page.contains("<?") {
        bail!("The painting page has server code Ocadox doesn't know how to leave out. Tell Ocadox's author which version of the app this is.");
    }
    Ok(page)
}

/// Write the page next to Ocadox's other files (only when the app changed) and
/// return the folder it's in.
fn page_dir(engine: &Engine) -> Result<PathBuf> {
    let app = app_file(engine).ok_or_else(|| anyhow!("Ocadox doesn't know where your art app is. Set it in Improve > Images and video, or art.app in the config."))?;
    let page = extract(&std::fs::read_to_string(&app).with_context(|| format!("Couldn't read {}", app.display()))?)?;
    let dir = crate::media::dir(engine).join("art");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("page.html");
    if std::fs::read_to_string(&file).ok().as_deref() != Some(page.as_str()) {
        std::fs::write(&file, page)?;
    }
    Ok(dir)
}

#[derive(Debug, Clone, Default)]
pub struct Paint {
    /// "mine" (your style), a subject like "landscape", or with a photo a
    /// photo style like "oil" or "kintsugi".
    pub style: String,
    pub seed: Option<u32>,
    /// A photo to repaint (Paint my photo).
    pub photo: Option<PathBuf>,
    /// For a process video: its length, and shape (sq, vt, ig, hz).
    pub seconds: Option<u32>,
    pub shape: Option<String>,
    pub sound: bool,
    /// The app's cream print border: None keeps the app's setting.
    pub border: Option<bool>,
}

async fn open(engine: &Engine, p: &Paint) -> Result<(crate::browser::Session, u32, String)> {
    let dir = page_dir(engine)?;
    let browser = crate::browser::browser_path(engine).ok_or_else(|| anyhow!("Painting needs Chrome, Chromium or Edge. Install one, or set look.browser in the config."))?;
    let mut s = crate::browser::Session::start(&browser, &dir.to_string_lossy(), 1300, 1300).await?;
    s.open("page.html").await?;
    for _ in 0..100 {
        if s.eval("typeof render === 'function' && typeof cv !== 'undefined'").await.ok() == Some(json!(true)) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let seed = p.seed.unwrap_or_else(rand::random::<u32>);
    let photo = match &p.photo {
        Some(f) => {
            let bytes = std::fs::read(f).with_context(|| format!("Couldn't read the photo {}", f.display()))?;
            let mime = match f.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str() {
                "jpg" | "jpeg" => "image/jpeg",
                "webp" => "image/webp",
                _ => "image/png",
            };
            format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
        }
        None => String::new(),
    };
    // Paint it: load the photo if there is one, check the style, render.
    let js = format!(
        r#"(async () => {{
  const seed = {seed} >>> 0, photo = {photo};
  let st = {style};
  if (photo) {{
    const img = new Image();
    await new Promise((ok, no) => {{ img.onload = ok; img.onerror = () => no(new Error('The photo could not be opened.')); img.src = photo; }});
    usePhoto(img);
    if (!st.startsWith('ph_')) st = 'ph_' + st;
  }}
  const known = photo ? Object.keys(PHOTO).map(k => 'ph_' + k) : STYLES.concat(['mine']);
  if (!known.includes(st)) return {{ error: 'unknown style', styles: known.map(k => k.replace(/^ph_/, '')) }};
  try {{ document.getElementById('seed').value = seed; }} catch (e) {{}}
  try {{ style = st; }} catch (e) {{}}
  try {{ if ({border} !== null) border = {border}; }} catch (e) {{}}
  render(seed, st, true);
  return {{ ok: true, style: st }};
}})()"#,
        photo = serde_json::to_string(&photo)?,
        style = serde_json::to_string(if p.style.is_empty() { "mine" } else { &p.style })?,
        border = serde_json::to_string(&p.border)?,
    );
    let r = s.eval(&js).await?;
    if r["error"].is_string() {
        let styles: Vec<&str> = r["styles"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
        bail!("There's no style called {}{}. Styles: {}.", p.style, if photo.is_empty() { "" } else { " for photos" }, styles.join(", "));
    }
    if r["ok"] != true {
        let errs = s.errors.join("; ");
        bail!("The art engine didn't paint it.{}", if errs.is_empty() { String::new() } else { format!(" It said: {errs}") });
    }
    let st = r["style"].as_str().unwrap_or_default().to_string();
    Ok((s, seed, st))
}

/// Paint a picture and save it as a PNG at `out`.
pub async fn paint(engine: &Engine, run_id: &str, p: &Paint, out: &Path) -> Result<String> {
    if out.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("png")) != Some(true) {
        bail!("Paintings are saved as .png.");
    }
    engine.bus.emit(json!({"type": "media", "state": "making", "runId": run_id, "kind": "painting", "prompt": format!("{} (seed {})", p.style, p.seed.map(|s| s.to_string()).unwrap_or_else(|| "new".into()))}));
    let started = std::time::Instant::now();
    let (mut s, seed, st) = open(engine, p).await?;
    let url = s.eval("cv.toDataURL('image/png')").await?;
    s.close().await;
    let b64 = url.as_str().and_then(|u| u.split_once(',')).map(|(_, b)| b).ok_or_else(|| anyhow!("The art engine gave no picture back."))?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64)?;
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(out, bytes)?;
    engine.bus.emit(json!({"type": "media", "state": "made", "runId": run_id, "kind": "painting", "path": out, "seconds": started.elapsed().as_secs()}));
    Ok(format!("Painted {} in {} with seed {seed} (no AI). The same seed and style always paint the same picture.", out.display(), st.trim_start_matches("ph_")))
}

/// Record a process video (the painting being made) and save it at `out`.
/// It plays in real time: a 70-second video takes about 70 seconds.
pub async fn process_video(engine: &Engine, run_id: &str, p: &Paint, out: &Path) -> Result<String> {
    let secs = p.seconds.unwrap_or(30).clamp(5, 600);
    let shape = p.shape.clone().filter(|s| ["sq", "vt", "ig", "hz"].contains(&s.as_str())).unwrap_or_else(|| "vt".into());
    engine.bus.emit(json!({"type": "media", "state": "making", "runId": run_id, "kind": "process video", "prompt": format!("{} ({secs}s)", p.style)}));
    let (mut s, seed, st) = open(engine, p).await?;
    // Set the video options, catch the recording, start it.
    let start = format!(
        r#"(() => {{
  const set = (id, v) => {{ const el = document.getElementById(id); if (el) {{ el.value = v; el.dispatchEvent(new Event('change')); }} }};
  set('vfmt', {shape}); set('vlen', 'custom'); set('vcustom', {secs}); set('vsnd', {snd});
  window.__ocadoxRec = {{ chunks: [], type: '', stopped: false, finished: false, err: '' }};
  const MR = window.MediaRecorder;
  window.MediaRecorder = class extends MR {{
    constructor(st, o) {{ super(st, o); window.__ocadoxRec.type = this.mimeType;
      this.addEventListener('dataavailable', e => {{ if (e.data && e.data.size) window.__ocadoxRec.chunks.push(e.data); }});
      this.addEventListener('stop', () => {{ window.__ocadoxRec.stopped = true; }}); }}
  }};
  playProcess(true).then(() => {{ window.__ocadoxRec.finished = true; }}).catch(e => {{ window.__ocadoxRec.err = String(e && e.message || e); }});
  return true;
}})()"#,
        shape = serde_json::to_string(&shape)?,
        snd = serde_json::to_string(if p.sound { "amb" } else { "none" })?,
    );
    s.eval(&start).await?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs as u64 + 180);
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let st = s.eval("({stopped: __ocadoxRec.stopped, finished: __ocadoxRec.finished, err: __ocadoxRec.err, n: __ocadoxRec.chunks.length})").await?;
        if let Some(e) = st["err"].as_str().filter(|e| !e.is_empty()) {
            bail!("The process video stopped: {e}");
        }
        if st["stopped"] == true && st["finished"] == true {
            break;
        }
        if std::time::Instant::now() > deadline {
            bail!("The process video took much longer than {secs} seconds. Try a shorter one.");
        }
    }
    let info = s.eval("(() => { window.__ocadoxBlob = new Blob(__ocadoxRec.chunks, {type: __ocadoxRec.type || 'video/webm'}); return [__ocadoxBlob.size, __ocadoxBlob.type]; })()").await?;
    let size = info[0].as_u64().unwrap_or(0);
    let mime = info[1].as_str().unwrap_or("video/webm").to_string();
    if size == 0 {
        bail!("The recording came back empty.");
    }
    let mut bytes = Vec::with_capacity(size as usize);
    let step = 3 << 20;
    let mut off = 0u64;
    while off < size {
        let js = format!("(async () => {{ const u = new Uint8Array(await __ocadoxBlob.slice({off}, {}).arrayBuffer()); let s = ''; for (let i = 0; i < u.length; i += 0x8000) s += String.fromCharCode.apply(null, u.subarray(i, i + 0x8000)); return btoa(s); }})()", off + step);
        let part = s.eval(&js).await?;
        bytes.extend(base64::engine::general_purpose::STANDARD.decode(part.as_str().unwrap_or(""))?);
        off += step;
    }
    s.close().await;
    // The browser decides the container: MP4 where it can, else WebM.
    let ext = if mime.contains("mp4") { "mp4" } else { "webm" };
    let out = if out.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case(ext)) == Some(true) { out.to_path_buf() } else { out.with_extension(ext) };
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&out, &bytes)?;
    engine.bus.emit(json!({"type": "media", "state": "made", "runId": run_id, "kind": "process video", "path": out, "seconds": secs}));
    Ok(format!("Recorded {} ({secs}s, {}, {:.1} MB) of {} with seed {seed} being painted (no AI).", out.display(), shape, bytes.len() as f64 / 1e6, st.trim_start_matches("ph_")))
}

/// A promotional piece: a painting with a headline, an optional subtitle and
/// button line, and your logo, laid out for one place it'll be posted.
#[derive(Debug, Clone, Default)]
pub struct Promo {
    /// thumbnail (YouTube 16:9), square, portrait (4:5 feed), story (9:16
    /// Shorts/Reels/TikTok), banner (3:1 header), poster (2:3).
    pub kind: String,
    pub title: String,
    pub subtitle: String,
    pub cta: String,
    pub logo: Option<PathBuf>,
    /// "sans" (bold, for games and ads) or "serif" (for art and prints).
    pub font: String,
    pub paint: Paint,
}

/// Width and height for each kind of promo.
pub fn promo_size(kind: &str) -> Option<(u32, u32)> {
    Some(match kind {
        "thumbnail" => (1280, 720),
        "square" => (1080, 1080),
        "portrait" => (1080, 1350),
        "story" => (1080, 1920),
        "banner" => (1500, 500),
        "poster" => (1800, 2700),
        _ => return None,
    })
}

/// Lay out the promo over the painting that's on the art canvas. Ocadox's own
/// layout code: the painting fills the frame, a soft shade in its own darkest
/// colour keeps the words readable, and the headline is sized to fit.
const PROMO_JS: &str = r#"(async (o) => {
  const W = o.w, H = o.h, c = document.createElement('canvas'); c.width = W; c.height = H; const g = c.getContext('2d');
  const src = document.getElementById('art');
  // Cover: the painting fills the frame, cropped from the middle.
  const s = Math.max(W / src.width, H / src.height), dw = src.width * s, dh = src.height * s;
  g.drawImage(src, (W - dw) / 2, (H - dh) / 2, dw, dh);
  // The painting's darkest common colour, for the shade and the button text.
  const px = src.getContext('2d').getImageData(0, 0, src.width, src.height).data; let best = [20, 20, 24], lum = 1e9;
  for (let i = 0; i < px.length; i += 4 * 997) { const l = px[i] * .3 + px[i + 1] * .59 + px[i + 2] * .11; if (l < lum && l > 8) { lum = l; best = [px[i], px[i + 1], px[i + 2]]; } }
  const dark = (a) => `rgba(${Math.round(best[0] * .45)},${Math.round(best[1] * .45)},${Math.round(best[2] * .45)},${a})`;
  const wide = W / H > 1.4, tall = H / W > 1.4, pad = Math.round(Math.min(W, H) * (wide ? .07 : .08));
  // Shade: from the left on wide pieces, from the bottom otherwise (and the top too on tall ones, for the logo).
  let gr = wide ? g.createLinearGradient(0, 0, W * .75, 0) : g.createLinearGradient(0, H, 0, H * .35);
  gr.addColorStop(0, dark(.88)); gr.addColorStop(.55, dark(.55)); gr.addColorStop(1, dark(0)); g.fillStyle = gr; g.fillRect(0, 0, W, H);
  if (tall) { gr = g.createLinearGradient(0, 0, 0, H * .22); gr.addColorStop(0, dark(.6)); gr.addColorStop(1, dark(0)); g.fillStyle = gr; g.fillRect(0, 0, W, H * .22); }
  const fam = o.font === 'serif' ? 'Georgia, "Times New Roman", serif' : '"Segoe UI", "Helvetica Neue", Arial, sans-serif';
  const weight = o.font === 'serif' ? '700' : '900', boxW = wide ? W * .55 : W - pad * 2;
  const lines = (text, size) => { g.font = `${weight} ${size}px ${fam}`; const out = []; let cur = '';
    for (const w of text.split(/\s+/).filter(Boolean)) { const t = cur ? cur + ' ' + w : w; if (g.measureText(t).width > boxW && cur) { out.push(cur); cur = w; } else cur = t; }
    if (cur) out.push(cur); return out; };
  // Headline: as big as fits in three lines (two on thumbnails and banners).
  const maxLines = wide ? 2 : 3; let size = Math.round(Math.min(W, H) * (wide ? .16 : .13)), tl = lines(o.title, size);
  while (size > 18 && (tl.length > maxLines || tl.some(l => (g.font = `${weight} ${size}px ${fam}`, g.measureText(l).width > boxW)))) { size -= 2; tl = lines(o.title, size); }
  const sub = o.subtitle ? (() => { const ss = Math.max(16, Math.round(size * .38)); g.font = `500 ${ss}px ${fam}`; return { size: ss, lines: lines(o.subtitle, ss).slice(0, 3) }; })() : null;
  const cta = o.cta ? Math.max(16, Math.round(size * .34)) : 0;
  const block = tl.length * size * 1.05 + (sub ? sub.lines.length * sub.size * 1.3 + size * .3 : 0) + (cta ? cta * 2.6 + size * .4 : 0);
  let y = wide ? (H - block) / 2 + size : H - pad - block + size;
  g.textBaseline = 'alphabetic'; g.fillStyle = '#fff'; g.shadowColor = dark(.6); g.shadowBlur = size * .15;
  g.font = `${weight} ${size}px ${fam}`; for (const l of tl) { g.fillText(l, pad, y); y += size * 1.05; }
  if (sub) { y += size * .3 - size * 1.05 + sub.size * 1.3; g.font = `500 ${sub.size}px ${fam}`; g.fillStyle = 'rgba(255,255,255,.92)'; for (const l of sub.lines) { g.fillText(l, pad, y); y += sub.size * 1.3; } y -= sub.size * 1.3; }
  g.shadowBlur = 0;
  if (cta) { y += size * .4 + cta * .6; g.font = `700 ${cta}px ${fam}`; const tw = g.measureText(o.cta).width, bh = cta * 2, bw = tw + cta * 2;
    g.fillStyle = '#fff'; g.beginPath(); g.roundRect(pad, y - bh * .5, bw, bh, bh / 2); g.fill(); g.fillStyle = dark(1).replace(/,1\)$/, ',1)'); g.fillText(o.cta, pad + cta, y + cta * .35); }
  if (o.logo) { const img = new Image(); await new Promise(r => { img.onload = r; img.onerror = r; img.src = o.logo; });
    if (img.naturalWidth) { const lh = Math.round(Math.min(W, H) * .11), lw = img.naturalWidth * lh / img.naturalHeight; g.drawImage(img, wide ? W - pad - lw : pad, pad, lw, lh); } }
  return c.toDataURL('image/png');
})"#;

/// Make a promo piece and save it as a PNG at `out`.
pub async fn promo(engine: &Engine, run_id: &str, p: &Promo, out: &Path) -> Result<String> {
    let (w, h) = promo_size(&p.kind).ok_or_else(|| anyhow!("There's no promo kind called {}. Kinds: thumbnail, square, portrait, story, banner, poster.", p.kind))?;
    if p.title.trim().is_empty() {
        bail!("A promo needs a title (the headline).");
    }
    if out.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("png")) != Some(true) {
        bail!("Promo pieces are saved as .png.");
    }
    engine.bus.emit(json!({"type": "media", "state": "making", "runId": run_id, "kind": "promo", "prompt": format!("{} {}: {}", p.kind, p.paint.style, p.title)}));
    // Full bleed: no print border on promo pieces.
    let paint = Paint { border: Some(false), ..p.paint.clone() };
    let (mut s, seed, st) = open(engine, &paint).await?;
    let logo = match &p.logo {
        Some(f) => format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(std::fs::read(f).with_context(|| format!("Couldn't read the logo {}", f.display()))?)),
        None => String::new(),
    };
    let o = json!({"w": w, "h": h, "title": p.title, "subtitle": p.subtitle, "cta": p.cta, "logo": logo, "font": p.font});
    let url = s.eval(&format!("{PROMO_JS}({o})")).await?;
    s.close().await;
    let b64 = url.as_str().and_then(|u| u.split_once(',')).map(|(_, b)| b).ok_or_else(|| anyhow!("The promo layout gave no picture back."))?;
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(out, base64::engine::general_purpose::STANDARD.decode(b64)?)?;
    engine.bus.emit(json!({"type": "media", "state": "made", "runId": run_id, "kind": "promo", "path": out, "seconds": 0}));
    Ok(format!("Made a {} promo ({w}×{h}) at {}: \"{}\" over a {} painting, seed {seed} (no AI).", p.kind, out.display(), p.title, st.trim_start_matches("ph_")))
}

/// For the app: where the app is, and whether painting works.
pub fn status(engine: &Engine) -> Value {
    json!({"app": engine.cfg.read().unwrap().art.app, "found": app_file(engine).is_some(), "browser": crate::browser::browser_path(engine).is_some(), "available": available(engine)})
}

#[cfg(test)]
mod tests {
    #[test]
    fn takes_the_painting_page_out_of_the_app() {
        let php = "<?php\nfunction login() {}\nfunction serve_app(bool $live = false): void { ?>\n<!DOCTYPE html><script>window.X={a:<?= json_encode($_SESSION['csrf']) ?>,b:<?= $live ? 'true' : 'false' ?>};</script>\n<?php }\n";
        let page = super::extract(php).unwrap();
        assert!(page.contains("window.X={a:null,b:null}"), "{page}");
        assert!(!page.contains("<?"));
        assert!(super::extract("<?php echo 1;").is_err());
    }
}
