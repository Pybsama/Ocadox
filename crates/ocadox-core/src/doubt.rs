//! Doubt highlighting.
//!
//! Local servers hand back each token's probability for free. When a lobe
//! writes a file, Ocadox maps those probabilities onto the lines it wrote and
//! flags the lines the model was least sure about, so the diff review can show
//! you where to look first.
//!
//! Raw probabilities are only a rough signal, so Ocadox also learns from what
//! happens next: at the end of each run it checks which written lines were
//! later changed (by a fix, a visual fix, or you), and per model picks the
//! threshold that best predicts "this line will need editing".

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

/// One line a model wrote, with the probability of its least likely token.
#[derive(Debug, Clone)]
pub struct Line {
    pub text: String,
    pub p: f64,
}

/// Map token log-probabilities onto the lines of the file content inside a
/// write_file / edit_file call. Returns None when the tokens don't line up
/// with the text (for example after the reply was repaired).
pub fn lines_from_reply(reply: &str, logprobs: &[(String, f64)]) -> Option<Vec<Line>> {
    if logprobs.is_empty() {
        return None;
    }
    let joined: String = logprobs.iter().map(|t| t.0.as_str()).collect();
    // Allow leading/trailing whitespace differences only.
    let offset = joined.find(reply.trim())?;
    let mut per_char: Vec<f64> = Vec::with_capacity(joined.len());
    for (tok, lp) in logprobs {
        for _ in tok.chars() {
            per_char.push(*lp);
        }
    }
    let chars: Vec<char> = joined.chars().collect();
    let start_char = joined[..offset].chars().count();
    let text: String = chars[start_char..].iter().collect();
    let lp = &per_char[start_char..];

    // Find the string value for "content" (write) or "newString"/"replace" (edit).
    let key_at = ["\"content\"", "\"newString\"", "\"replace\""].iter().filter_map(|k| text.find(k).map(|i| (i, k.len()))).min_by_key(|x| x.0)?;
    let tchars: Vec<char> = text.chars().collect();
    let mut i = text[..key_at.0 + key_at.1].chars().count();
    while i < tchars.len() && tchars[i] != '"' {
        i += 1;
    }
    i += 1; // past the opening quote

    let mut out = vec![];
    let mut cur = String::new();
    let mut cur_min = 0.0f64;
    let push = |cur: &mut String, cur_min: &mut f64, out: &mut Vec<Line>| {
        out.push(Line { text: std::mem::take(cur), p: cur_min.exp() });
        *cur_min = 0.0;
    };
    while i < tchars.len() {
        let c = tchars[i];
        let here = lp.get(i).copied().unwrap_or(0.0);
        if c == '"' {
            break;
        }
        if c == '\\' && i + 1 < tchars.len() {
            let n = tchars[i + 1];
            let both = here.min(lp.get(i + 1).copied().unwrap_or(0.0));
            i += 2;
            match n {
                'n' => {
                    cur_min = cur_min.min(both);
                    push(&mut cur, &mut cur_min, &mut out);
                }
                't' => {
                    cur.push('\t');
                    cur_min = cur_min.min(both);
                }
                'u' if i + 4 <= tchars.len() => {
                    let hex: String = tchars[i..i + 4].iter().collect();
                    if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                        cur.push(ch);
                    }
                    i += 4;
                    cur_min = cur_min.min(both);
                }
                other => {
                    cur.push(match other {
                        'r' => '\r',
                        'b' | 'f' => ' ',
                        x => x,
                    });
                    cur_min = cur_min.min(both);
                }
            }
            continue;
        }
        cur.push(c);
        cur_min = cur_min.min(here);
        i += 1;
    }
    if !cur.is_empty() {
        push(&mut cur, &mut cur_min, &mut out);
    }
    Some(out)
}

/// Per-model learned thresholds, from (probability, was-the-line-changed-later) samples.
pub struct Calibration {
    file: std::path::PathBuf,
    data: Mutex<BTreeMap<String, Vec<(f64, bool)>>>,
}

const MAX_SAMPLES: usize = 5000;
const CANDIDATES: [f64; 9] = [0.1, 0.2, 0.3, 0.35, 0.4, 0.5, 0.6, 0.7, 0.8];

impl Calibration {
    pub fn new(state_dir: &Path) -> Self {
        let file = state_dir.join("doubt.json");
        let mut data = BTreeMap::new();
        if let Ok(Value::Object(o)) = std::fs::read_to_string(&file).map(|t| serde_json::from_str(&t).unwrap_or(Value::Null)) {
            for (m, v) in o {
                let samples = v["samples"].as_array().map(|a| a.iter().filter_map(|s| Some((s[0].as_f64()?, s[1].as_bool()?))).collect()).unwrap_or_default();
                data.insert(m, samples);
            }
        }
        Self { file, data: Mutex::new(data) }
    }

    pub fn add(&self, model: &str, samples: &[(f64, bool)]) {
        let mut d = self.data.lock().unwrap();
        let v = d.entry(model.to_string()).or_default();
        v.extend_from_slice(samples);
        if v.len() > MAX_SAMPLES {
            let cut = v.len() - MAX_SAMPLES;
            v.drain(..cut);
        }
        let json: serde_json::Map<String, Value> = d
            .iter()
            .map(|(m, s)| (m.clone(), json!({"threshold": best_threshold(s), "samples": s.iter().map(|(p, c)| json!([p, c])).collect::<Vec<_>>()})))
            .collect();
        let _ = std::fs::write(&self.file, serde_json::to_string(&Value::Object(json)).unwrap_or_default());
    }

    /// The learned threshold for a model, or `default` until there's enough evidence.
    pub fn threshold(&self, model: &str, default: f64) -> f64 {
        self.data.lock().unwrap().get(model).and_then(|s| (s.len() >= 200 && s.iter().filter(|x| x.1).count() >= 10).then(|| best_threshold(s))).unwrap_or(default)
    }
}

/// The threshold whose flags best predict later edits (highest F1).
pub fn best_threshold(samples: &[(f64, bool)]) -> f64 {
    let mut best = (0.35, -1.0);
    for t in CANDIDATES {
        let tp = samples.iter().filter(|(p, c)| *p < t && *c).count() as f64;
        let fp = samples.iter().filter(|(p, c)| *p < t && !*c).count() as f64;
        let fn_ = samples.iter().filter(|(p, c)| *p >= t && *c).count() as f64;
        let f1 = if tp == 0.0 { 0.0 } else { 2.0 * tp / (2.0 * tp + fp + fn_) };
        if f1 > best.1 {
            best = (t, f1);
        }
    }
    best.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_probabilities_onto_written_lines() {
        let reply = r#"{"tool": "write_file", "args": {"path": "a.rs", "content": "fn a() {\n    return 4;\n}\n"}}"#;
        // Tokenize in 3-char pieces; make the tokens around "return 4" unlikely.
        let chars: Vec<char> = reply.chars().collect();
        let ret = reply.find("return").unwrap();
        let toks: Vec<(String, f64)> = chars
            .chunks(3)
            .scan(0usize, |pos, c| {
                let s: String = c.iter().collect();
                let start = *pos;
                *pos += s.len();
                let lp = if start + 3 > ret && start < ret + 9 { -2.0 } else { -0.01 };
                Some((s, lp))
            })
            .collect();
        let lines = lines_from_reply(reply, &toks).unwrap();
        assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), vec!["fn a() {", "    return 4;", "}"]);
        assert!(lines[1].p < 0.2, "{:?}", lines);
        assert!(lines[0].p > 0.9);
    }

    #[test]
    fn learns_a_threshold_from_edits() {
        // Lines below 0.6 tend to get edited in this history.
        let mut s = vec![];
        for i in 0..300 {
            let p = (i % 10) as f64 / 10.0 + 0.05;
            s.push((p, p < 0.6));
        }
        assert_eq!(best_threshold(&s), 0.6);
    }
}
