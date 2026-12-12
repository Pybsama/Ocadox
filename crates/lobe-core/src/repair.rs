//! Turns sloppy model output into usable JSON.
//!
//! Small local models wrap JSON in prose or code fences, use single quotes,
//! leave trailing commas, write Python's True/None, or use a different tool-call
//! shape. This fixes what it can; when it can't, the error is short and
//! specific so it can go straight back to the model.

use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

pub struct Parsed {
    pub value: Value,
    /// True when the text had to be fixed, not just found.
    pub repaired: bool,
}

fn re(pat: &'static str, cell: &'static OnceLock<Regex>) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

/// Parse the first JSON object in `text`, repairing common mistakes.
pub fn json(text: &str) -> Result<Parsed> {
    static THINK: OnceLock<Regex> = OnceLock::new();
    static FENCE: OnceLock<Regex> = OnceLock::new();
    static TOOLCALL: OnceLock<Regex> = OnceLock::new();
    let text = re(r"(?s)<think>.*?</think>", &THINK).replace_all(text, "");
    let text = text.trim();

    let mut tries: Vec<String> = vec![text.to_string()];
    for c in re(r"(?s)```(?:json)?\s*(.*?)```", &FENCE).captures_iter(text) {
        tries.push(c[1].to_string());
    }
    if let Some(c) = re(r"(?s)<tool_call>(.*?)</tool_call>", &TOOLCALL).captures(text) {
        tries.push(c[1].to_string());
    }
    let obj = first_object(text);
    if let Some(o) = &obj {
        tries.push(o.clone());
    }

    for t in &tries {
        if let Ok(v) = serde_json::from_str::<Value>(t.trim()) {
            if v.is_object() || v.is_array() {
                return Ok(Parsed { value: v, repaired: false });
            }
        }
    }
    for t in &tries {
        let fixed = fix(t.trim());
        if let Ok(v) = serde_json::from_str::<Value>(&fixed) {
            if v.is_object() || v.is_array() {
                return Ok(Parsed { value: v, repaired: true });
            }
        }
        if let Some(inner) = first_object(&fixed) {
            if let Ok(v) = serde_json::from_str::<Value>(&inner) {
                if v.is_object() {
                    return Ok(Parsed { value: v, repaired: true });
                }
            }
        }
    }
    Err(anyhow!(if obj.is_none() { "No JSON object found in the reply." } else { "The JSON in the reply could not be parsed." }))
}

pub struct ToolSpec {
    pub required: Vec<String>,
}

/// Normalize the many tool-call shapes models produce into (tool, args).
pub fn tool_call(text: &str, tools: &[(String, ToolSpec)]) -> Result<(String, Map<String, Value>, bool)> {
    let p = json(text)?;
    let mut j = p.value;
    if let Some(first) = j.get("tool_calls").and_then(|t| t.get(0)).cloned() {
        j = first;
    }
    if let Some(f) = j.get("function").filter(|f| f.is_object()).cloned() {
        j = f;
    }
    let name = ["tool", "name", "action"].iter().find_map(|k| j.get(*k).and_then(Value::as_str)).map(String::from);
    let mut args = ["args", "arguments", "parameters", "input"].iter().find_map(|k| j.get(*k).cloned()).unwrap_or(Value::Object(Map::new()));
    if let Value::String(s) = &args {
        args = serde_json::from_str(s).or_else(|_| json(s).map(|p| p.value))?;
    }
    let Some(mut name) = name.filter(|n| !n.is_empty()) else {
        bail!("The reply has no \"tool\" field. Reply with {{\"tool\": \"<name>\", \"args\": {{...}}}}.");
    };
    if !tools.iter().any(|(n, _)| *n == name) {
        let (close, d) = tools.iter().map(|(n, _)| (n.clone(), levenshtein(&name.to_lowercase(), &n.to_lowercase()))).min_by_key(|x| x.1).unwrap_or_default();
        if !close.is_empty() && d <= 3 {
            name = close;
        } else {
            bail!("There is no tool called \"{name}\". Available: {}.", tools.iter().map(|t| t.0.as_str()).collect::<Vec<_>>().join(", "));
        }
    }
    let Value::Object(args) = args else { bail!("\"args\" must be an object.") };
    let spec = &tools.iter().find(|(n, _)| *n == name).unwrap().1;
    for req in &spec.required {
        if !args.contains_key(req) {
            bail!("The {name} tool needs \"{req}\" in args.");
        }
    }
    Ok((name, args, p.repaired))
}

/// The first balanced {...} span, aware of strings. Closes it if the model stopped early.
pub fn first_object(s: &str) -> Option<String> {
    let start = s.find('{')?;
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 1;
            } else if c == q {
                quote = None;
            }
        } else if c == b'"' || c == b'\'' {
            quote = Some(c);
        } else if c == b'{' {
            depth += 1;
        } else if c == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(s[start..=i].to_string());
            }
        }
        i += 1;
    }
    let mut out = s[start..].to_string();
    if quote == Some(b'"') {
        out.push('"');
    }
    out.push_str(&"}".repeat(depth.max(0) as usize));
    Some(out)
}

pub fn fix(s: &str) -> String {
    let s = s.replace(['\u{201C}', '\u{201D}'], "\"").replace(['\u{2018}', '\u{2019}'], "'");
    let s = single_to_double(&s);
    outside_strings(&s, |chunk| {
        static T: OnceLock<Regex> = OnceLock::new();
        static F: OnceLock<Regex> = OnceLock::new();
        static N: OnceLock<Regex> = OnceLock::new();
        static K: OnceLock<Regex> = OnceLock::new();
        static C: OnceLock<Regex> = OnceLock::new();
        let c = re(r"\bTrue\b", &T).replace_all(chunk, "true");
        let c = re(r"\bFalse\b", &F).replace_all(&c, "false");
        let c = re(r"\b(None|undefined)\b", &N).replace_all(&c, "null");
        let c = re(r"([{,]\s*)([A-Za-z_][A-Za-z0-9_]*)\s*:", &K).replace_all(&c, "$1\"$2\":");
        re(r",\s*([}\]])", &C).replace_all(&c, "$1").into_owned()
    })
}

/// Apply `f` only to text outside "double-quoted" strings.
fn outside_strings(s: &str, f: impl Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut buf = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            out.push_str(&f(&buf));
            buf.clear();
            let mut lit = String::from('"');
            while let Some(d) = chars.next() {
                lit.push(d);
                if d == '\\' {
                    if let Some(e) = chars.next() {
                        lit.push(e);
                    }
                } else if d == '"' {
                    break;
                }
            }
            out.push_str(&lit);
        } else {
            buf.push(c);
        }
    }
    out.push_str(&f(&buf));
    out
}

fn single_to_double(s: &str) -> String {
    let mut out = String::new();
    let mut inq: Option<char> = None;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match inq {
            None => {
                if c == '"' || c == '\'' {
                    inq = Some(c);
                    out.push('"');
                } else {
                    out.push(c);
                }
            }
            Some(q) => {
                if c == '\\' {
                    if let Some(n) = chars.next() {
                        if q == '\'' && n == '\'' {
                            out.push('\'');
                        } else {
                            out.push(c);
                            out.push(n);
                        }
                    }
                } else if c == q {
                    inq = None;
                    out.push('"');
                } else if c == '"' && q == '\'' {
                    out.push_str("\\\"");
                } else {
                    out.push(c);
                }
            }
        }
    }
    out
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tools() -> Vec<(String, ToolSpec)> {
        vec![("read_file".into(), ToolSpec { required: vec!["path".into()] }), ("finish".into(), ToolSpec { required: vec!["summary".into()] })]
    }

    #[test]
    fn clean_json() {
        assert_eq!(json(r#"{"a": 1}"#).unwrap().value, json!({"a": 1}));
    }
    #[test]
    fn prose_and_fences() {
        assert_eq!(json("Sure!\n```json\n{\"a\": [1, 2]}\n```\nDone.").unwrap().value, json!({"a": [1, 2]}));
    }
    #[test]
    fn single_quotes_trailing_commas() {
        let p = json("{'tool': 'x', 'args': {'p': '.',},}").unwrap();
        assert_eq!(p.value, json!({"tool": "x", "args": {"p": "."}}));
        assert!(p.repaired);
    }
    #[test]
    fn python_literals_unquoted_keys() {
        assert_eq!(json("{ok: True, v: None}").unwrap().value, json!({"ok": true, "v": null}));
    }
    #[test]
    fn apostrophes_in_strings() {
        assert_eq!(json(r#"{"t": "it's fine",}"#).unwrap().value, json!({"t": "it's fine"}));
    }
    #[test]
    fn cut_off_json() {
        assert_eq!(json(r#"{"tool": "finish", "args": {"summary": "ok"#).unwrap().value, json!({"tool": "finish", "args": {"summary": "ok"}}));
    }
    #[test]
    fn think_blocks() {
        assert_eq!(json(r#"<think>{"no": 1}</think>{"yes": 1}"#).unwrap().value, json!({"yes": 1}));
    }
    #[test]
    fn openai_function_shape() {
        let (n, a, _) = tool_call(r#"{"function": {"name": "read_file", "arguments": "{\"path\": \"a.rs\"}"}}"#, &tools()).unwrap();
        assert_eq!(n, "read_file");
        assert_eq!(a["path"], "a.rs");
    }
    #[test]
    fn near_miss_name() {
        assert_eq!(tool_call(r#"{"tool": "readfile", "args": {"path": "x"}}"#, &tools()).unwrap().0, "read_file");
    }
    #[test]
    fn missing_arg() {
        let e = tool_call(r#"{"tool": "read_file", "args": {}}"#, &tools()).err().unwrap();
        assert!(e.to_string().contains("\"path\""));
    }
}
