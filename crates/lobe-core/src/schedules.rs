//! Tasks that run by themselves: "every night at 3, fix lint", "Mondays at 8,
//! update dependencies". A scheduled run works unattended (commands that need
//! approval are refused) and is left on its own branch for you to review in
//! the morning. If something else is running at the set time, it waits up to
//! an hour for the GPU to free up, then tries again the next scheduled day.

use crate::config::ScheduleSpec;
use crate::engine::{Engine, RunOpts};
use crate::proc;
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

pub struct Now {
    pub hhmm: String,
    pub day: String,
    pub date: String,
}

/// Local time, weekday and date, without depending on the locale.
pub async fn now() -> Option<Now> {
    let r = if cfg!(windows) {
        proc::run_str(&["powershell", "-NoProfile", "-Command", "$d=Get-Date; '{0:HH:mm} {1} {0:yyyy-MM-dd}' -f $d,[int]$d.DayOfWeek"], None, 10).await
    } else {
        proc::run_str(&["date", "+%H:%M %u %F"], None, 5).await
    };
    let parts: Vec<&str> = r.out.split_whitespace().collect();
    let [hhmm, d, date] = parts.as_slice() else { return None };
    let n: usize = d.parse().ok()?;
    // date %u: Monday=1..Sunday=7. PowerShell DayOfWeek: Sunday=0..Saturday=6.
    let idx = if cfg!(windows) { (n + 6) % 7 } else { n.checked_sub(1)? };
    Some(Now { hhmm: hhmm.to_string(), day: DAYS.get(idx)?.to_string(), date: date.to_string() })
}

fn minutes(hhmm: &str) -> Option<i32> {
    let (h, m) = hhmm.split_once(':')?;
    let (h, m): (i32, i32) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some(h * 60 + m)
}

/// Is `s` due at `now`, given the date it last ran?
pub fn due(s: &ScheduleSpec, now: &Now, last: Option<&str>) -> bool {
    if !s.enabled || s.task.trim().is_empty() || last == Some(now.date.as_str()) {
        return false;
    }
    if !s.days.is_empty() && !s.days.iter().any(|d| d.to_lowercase().starts_with(&now.day)) {
        return false;
    }
    match (minutes(&s.at), minutes(&now.hhmm)) {
        (Some(at), Some(n)) => n >= at && n < at + 60,
        _ => false,
    }
}

fn state_path(engine: &Engine) -> std::path::PathBuf {
    engine.cfg.read().unwrap().state_dir().join("schedules.json")
}

fn last_runs(engine: &Engine) -> BTreeMap<String, String> {
    std::fs::read_to_string(state_path(engine)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn mark(engine: &Engine, name: &str, date: &str) {
    let mut m = last_runs(engine);
    m.insert(name.to_string(), date.to_string());
    let _ = std::fs::write(state_path(engine), serde_json::to_string_pretty(&m).unwrap_or_default());
}

pub fn start_now(engine: &Arc<Engine>, s: &ScheduleSpec) -> Result<String> {
    let opts = RunOpts { mode: Some(s.mode.clone()), unattended: true, source: Some(format!("schedule: {}", s.name)), ..Default::default() };
    let run = engine.start_run_opts(&s.task, opts)?;
    engine.bus.emit(json!({"type": "schedule", "name": s.name, "runId": run.id}));
    Ok(run.id.clone())
}

/// Background loop.
pub fn run(engine: Arc<Engine>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let list = engine.cfg.read().unwrap().schedules.clone();
            if list.iter().all(|s| !s.enabled) {
                continue;
            }
            let Some(now) = now().await else { continue };
            let busy = engine.runs.lock().unwrap().iter().any(|r| r.active()) || engine.job.lock().unwrap().is_some();
            if busy {
                continue;
            }
            let last = last_runs(&engine);
            if let Some(s) = list.iter().find(|s| due(s, &now, last.get(&s.name).map(String::as_str))) {
                mark(&engine, &s.name, &now.date);
                if let Err(e) = start_now(&engine, s) {
                    engine.bus.emit(json!({"type": "log", "level": "warn", "text": format!("Scheduled task \"{}\" couldn't start: {e}", s.name)}));
                }
            }
        }
    });
}

pub fn list(engine: &Engine) -> Value {
    let last = last_runs(engine);
    json!(engine.cfg.read().unwrap().schedules.iter().map(|s| json!({
        "name": s.name, "task": s.task, "at": s.at, "days": s.days, "enabled": s.enabled, "mode": s.mode,
        "last": last.get(&s.name),
    })).collect::<Vec<_>>())
}

/// Replace the list (from the app) and save it to lobe.config.json.
pub fn save(engine: &Engine, v: &Value) -> Result<Value> {
    let arr = v.as_array().cloned().unwrap_or_default();
    let mut out: Vec<ScheduleSpec> = vec![];
    for (i, s) in arr.iter().enumerate() {
        let mut spec: ScheduleSpec = serde_json::from_value(s.clone()).unwrap_or_default();
        spec.task = spec.task.trim().to_string();
        if spec.task.is_empty() {
            bail!("Scheduled task {} has no task.", i + 1);
        }
        if minutes(&spec.at).is_none() {
            bail!("\"{}\" isn't a time. Use 24-hour HH:MM, like 03:00.", spec.at);
        }
        spec.days.retain(|d| DAYS.iter().any(|x| d.to_lowercase().starts_with(x)));
        if spec.name.trim().is_empty() {
            spec.name = spec.task.chars().take(40).collect();
        }
        if out.iter().any(|o| o.name == spec.name) {
            bail!("Two scheduled tasks are named \"{}\". Give each its own name.", spec.name);
        }
        if spec.mode != "ask" {
            spec.mode = "build".into();
        }
        out.push(spec);
    }
    {
        let mut c = engine.cfg.write().unwrap();
        c.schedules = out.clone();
        c.persist(|raw| raw["schedules"] = serde_json::to_value(&out).unwrap_or(json!([])));
    }
    Ok(list(engine))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(h: &str, d: &str) -> Now {
        Now { hhmm: h.into(), day: d.into(), date: "2026-12-12".into() }
    }

    #[test]
    fn when_due() {
        let s = ScheduleSpec { name: "lint".into(), task: "fix lint".into(), at: "03:00".into(), ..Default::default() };
        assert!(due(&s, &now("03:00", "sat"), None));
        assert!(due(&s, &now("03:59", "sat"), None), "waits up to an hour for the GPU");
        assert!(!due(&s, &now("04:00", "sat"), None));
        assert!(!due(&s, &now("02:59", "sat"), None));
        assert!(!due(&s, &now("03:10", "sat"), Some("2026-12-12")), "once a day");
        let weekdays = ScheduleSpec { days: vec!["mon".into(), "Friday".into()], ..s.clone() };
        assert!(!due(&weekdays, &now("03:00", "sat"), None));
        assert!(due(&weekdays, &now("03:00", "fri"), None));
    }
}
