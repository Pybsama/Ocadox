//! Pass/fail counts per model per skill, from the checker. Feeds "learned" routing.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

pub type Counts = BTreeMap<String, BTreeMap<String, (u32, u32)>>;

pub struct History {
    file: PathBuf,
    data: Mutex<Counts>,
}

impl History {
    pub fn new(state_dir: PathBuf) -> Self {
        let file = state_dir.join("history.json");
        let mut data = Counts::new();
        if let Ok(text) = std::fs::read_to_string(&file) {
            if let Ok(Value::Object(models)) = serde_json::from_str::<Value>(&text) {
                for (m, skills) in models {
                    if let Value::Object(skills) = skills {
                        for (s, c) in skills {
                            let p = c["pass"].as_u64().unwrap_or(0) as u32;
                            let f = c["fail"].as_u64().unwrap_or(0) as u32;
                            data.entry(m.clone()).or_default().insert(s, (p, f));
                        }
                    }
                }
            }
        }
        Self { file, data: Mutex::new(data) }
    }

    pub fn record(&self, model: &str, skill: &str, passed: bool) {
        let mut d = self.data.lock().unwrap();
        let e = d.entry(model.to_string()).or_default().entry(skill.to_string()).or_insert((0, 0));
        if passed {
            e.0 += 1;
        } else {
            e.1 += 1;
        }
        let _ = std::fs::write(&self.file, serde_json::to_string_pretty(&Self::to_json(&d)).unwrap_or_default());
    }

    /// (pass, fail)
    pub fn get(&self, model: &str, skill: &str) -> (u32, u32) {
        self.data.lock().unwrap().get(model).and_then(|s| s.get(skill)).copied().unwrap_or((0, 0))
    }

    pub fn for_model(&self, model: &str) -> Value {
        let d = self.data.lock().unwrap();
        let mut o = serde_json::Map::new();
        if let Some(s) = d.get(model) {
            for (k, (p, f)) in s {
                o.insert(k.clone(), serde_json::json!({"pass": p, "fail": f}));
            }
        }
        Value::Object(o)
    }

    fn to_json(d: &Counts) -> Value {
        let mut o = serde_json::Map::new();
        for (m, s) in d {
            let mut so = serde_json::Map::new();
            for (k, (p, f)) in s {
                so.insert(k.clone(), serde_json::json!({"pass": p, "fail": f}));
            }
            o.insert(m.clone(), Value::Object(so));
        }
        Value::Object(o)
    }
}
