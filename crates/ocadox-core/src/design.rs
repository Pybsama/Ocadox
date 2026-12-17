//! The project's design brief.
//!
//! A short Markdown file with your colors, fonts, spacing and layout rules,
//! plus up to three reference images. Every UI step gets the brief in its
//! instructions, and every visual review and visual tournament is judged
//! against the brief and the images, so pages come out looking like yours
//! rather than like every other generated page.
//!
//! Ocadox reads `DESIGN.md` at the project root if it exists (so it can be
//! committed and shared), otherwise `.ocadox/design.md`. Reference images live
//! in `.ocadox/design/`.

use crate::engine::Engine;
use anyhow::{bail, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::path::PathBuf;

pub const MAX_IMAGES: usize = 3;
const MAX_IMAGE_BYTES: usize = 6_000_000;
const MAX_BRIEF_CHARS: usize = 6000;
const IMAGE_EXTS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

pub const TEMPLATE: &str = "# Design brief

## Feel
Calm, precise, a little playful. Feels like a well-made tool, not a marketing page.

## Colors
- Background: #10233f (deep navy)
- Text: #e8eef7
- Accent: #ffd84a (buttons, links, focus), used sparingly
- Muted: #8aa0bf

## Type
- Headings and body: Inter, 16px body, 1.5 line height
- Code and numbers: JetBrains Mono

## Layout
- Content left-aligned, max 72ch for text
- 8px spacing grid; generous space between sections
- Buttons: solid accent for the one main action, outlined for the rest

## Avoid
- Gradients, drop shadows on everything, stock icons in circles
- Centered walls of text
";

fn root(engine: &Engine) -> PathBuf {
    PathBuf::from(&engine.cfg.read().unwrap().workspace)
}

fn state(engine: &Engine) -> PathBuf {
    engine.cfg.read().unwrap().state_dir()
}

/// Where the brief is read from (and saved to).
pub fn brief_path(engine: &Engine) -> PathBuf {
    let shared = root(engine).join("DESIGN.md");
    if shared.is_file() {
        shared
    } else {
        state(engine).join("design.md")
    }
}

fn image_dir(engine: &Engine) -> PathBuf {
    state(engine).join("design")
}

/// The brief text, trimmed. None when there isn't one.
pub fn brief(engine: &Engine) -> Option<String> {
    let t = std::fs::read_to_string(brief_path(engine)).ok()?;
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    Some(t.chars().take(MAX_BRIEF_CHARS).collect())
}

/// Reference images: (file name, bytes), at most three.
pub fn images(engine: &Engine) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(image_dir(engine))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
            if !IMAGE_EXTS.contains(&ext.as_str()) {
                return None;
            }
            let b = std::fs::read(e.path()).ok()?;
            (b.len() <= MAX_IMAGE_BYTES).then_some((name, b))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.truncate(MAX_IMAGES);
    v
}

pub fn mime(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "image/png",
    }
}

pub fn data_url(name: &str, bytes: &[u8]) -> String {
    format!("data:{};base64,{}", mime(name), base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// The text a coder gets on a UI step.
pub fn for_coder(engine: &Engine) -> Option<String> {
    let b = brief(engine)?;
    let refs = images(engine);
    let refs = if refs.is_empty() {
        String::new()
    } else {
        format!("\nThe reviewer will also compare your page with these reference images: {}.", refs.iter().map(|r| r.0.as_str()).collect::<Vec<_>>().join(", "))
    };
    Some(format!("This project has a design brief. Follow it exactly; it overrides your own taste.{refs}\n\n<design-brief>\n{b}\n</design-brief>"))
}

/// What the UI shows and edits.
pub fn status(engine: &Engine) -> Value {
    let path = brief_path(engine);
    let shared = path.ends_with("DESIGN.md");
    json!({
        "text": std::fs::read_to_string(&path).unwrap_or_default(),
        "path": path.to_string_lossy(),
        "shared": shared,
        "template": TEMPLATE,
        "images": images(engine).iter().map(|(n, b)| json!({"name": n, "url": data_url(n, b)})).collect::<Vec<_>>(),
        "max_images": MAX_IMAGES,
    })
}

pub fn save(engine: &Engine, text: &str) -> Result<()> {
    let p = brief_path(engine);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(p, text)?;
    Ok(())
}

fn safe_name(name: &str) -> Result<String> {
    let base = std::path::Path::new(name).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let clean: String = base.chars().map(|c| if c.is_alphanumeric() || "._- ".contains(c) { c } else { '-' }).collect();
    let ext = clean.rsplit('.').next().unwrap_or("").to_lowercase();
    if clean.is_empty() || clean.starts_with('.') || !IMAGE_EXTS.contains(&ext.as_str()) {
        bail!("Reference images must be PNG, JPEG or WebP.");
    }
    Ok(clean)
}

/// Add a reference image from base64 (with or without a data: prefix).
pub fn add_image(engine: &Engine, name: &str, b64: &str) -> Result<String> {
    let name = safe_name(name)?;
    if images(engine).len() >= MAX_IMAGES {
        bail!("There are already {MAX_IMAGES} reference images. Remove one first.");
    }
    let raw = b64.split_once(',').map(|x| x.1).unwrap_or(b64);
    let bytes = base64::engine::general_purpose::STANDARD.decode(raw.trim()).map_err(|_| anyhow::anyhow!("That image couldn't be read."))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        bail!("That image is over 6 MB. Use a smaller screenshot.");
    }
    let dir = image_dir(engine);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(&name), bytes)?;
    Ok(name)
}

pub fn remove_image(engine: &Engine, name: &str) -> Result<()> {
    let name = safe_name(name)?;
    let _ = std::fs::remove_file(image_dir(engine).join(name));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned() {
        assert_eq!(safe_name("../../etc/a b.png").unwrap(), "a b.png");
        assert!(safe_name("evil.sh").is_err());
        assert!(safe_name(".png").is_err());
    }
}
