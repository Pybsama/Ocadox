//! Engine tests, all on the demo backend: no GPU or models needed.

use ocadox_core::hw::vram;
use ocadox_core::run::Run;
use ocadox_core::{localbench, tools, Config, Engine};
use serde_json::{json, Value};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

const DEMO: &str = include_str!("../../../config/demo.config.json");

fn tmp_repo() -> String {
    let d = std::env::temp_dir().join(format!("ocadox-test-{:08x}", rand::random::<u32>()));
    std::fs::create_dir_all(&d).unwrap();
    let sh = |args: &[&str]| assert!(Command::new("git").args(args).current_dir(&d).output().unwrap().status.success());
    sh(&["init", "-q"]);
    std::fs::write(d.join("README.md"), "hi\n").unwrap();
    sh(&["add", "."]);
    sh(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
    d.to_string_lossy().into_owned()
}

fn demo_cfg(ws: &str, patch: Value) -> Config {
    let mut raw: Value = serde_json::from_str(DEMO).unwrap();
    if let (Some(o), Some(p)) = (raw.as_object_mut(), patch.as_object()) {
        for (k, v) in p {
            o.insert(k.clone(), v.clone());
        }
    }
    Config::from_json(raw, None, Some(ws)).unwrap()
}

#[test]
fn vram_exact_kv() {
    let m: ocadox_core::config::ModelSpec = serde_json::from_value(json!({
        "id": "x", "backend": "b", "model": "m", "file_gb": 19.0, "ctx": 32768, "layers": 64, "kv_heads": 8, "head_dim": 128
    }))
    .unwrap();
    // 2 × 64 × 32768 × 8 × 128 × 2 bytes = 8.59 GB
    let e = vram::estimate(&m, None);
    assert_eq!(e.kv, 8.59);
    assert!(e.exact);
    assert!(vram::max_context(&m, 24.0) < vram::max_context(&m, 40.0));
}

#[tokio::test]
async fn routing_scores_pins_rules() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    assert_eq!(e.router.route("code").unwrap().model, "coder-24b");
    assert_eq!(e.router.route("vision").unwrap().model, "eyes-7b");
    assert_eq!(e.router.route("plan").unwrap().model, "brain-7b");

    let e = Engine::new(demo_cfg(&ws, json!({"pins": {"code": "reasoner-14b"}})), true);
    assert_eq!(e.router.route("code").unwrap().model, "reasoner-14b");

    let e = Engine::new(demo_cfg(&ws, json!({"routing": "rules", "rules": {"reason": "coder-24b"}})), true);
    assert_eq!(e.router.route("reason").unwrap().model, "coder-24b");

    let mut cfg = demo_cfg(&ws, json!({}));
    cfg.governor.vram_budget_gb = 12.0;
    let e = Engine::new(cfg, true);
    assert_ne!(e.router.route("code").unwrap().model, "coder-24b", "too big for a 12 GB budget");
}

#[tokio::test]
async fn learned_routing_follows_results() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"routing": "learned"})), true);
    for _ in 0..12 {
        e.history.record("coder-24b", "code", false);
        e.history.record("reasoner-14b", "code", true);
    }
    assert_eq!(e.router.route("code").unwrap().model, "reasoner-14b");
}

#[tokio::test]
async fn scheduler_evicts_lru_and_respects_budget() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    for id in ["coder-24b", "reasoner-14b", "eyes-7b"] {
        e.scheduler.acquire(id, None).await.unwrap();
        e.scheduler.release(id);
        assert!(e.scheduler.used() <= e.scheduler.budget() + 0.001, "over budget after {id}");
    }
    assert!(!e.scheduler.is_resident("coder-24b"), "coder should have been evicted");
    assert!(e.scheduler.is_resident("eyes-7b"));

    let mut cfg = demo_cfg(&ws, json!({}));
    cfg.governor.vram_budget_gb = 8.0;
    let e = Engine::new(cfg, true);
    let err = e.scheduler.acquire("coder-24b", None).await.unwrap_err().to_string();
    assert!(err.contains("VRAM budget"), "{err}");
}

#[test]
fn paths_stay_inside_the_project() {
    assert!(tools::resolve("/p", "../../etc/passwd").is_err());
    assert!(tools::resolve("/p", ".git/config").is_err());
    assert_eq!(tools::resolve("/p", "a/../b.rs").unwrap().to_string_lossy(), "/p/b.rs");
}

#[tokio::test]
async fn approvals_wait_and_allowlist_passes() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "allowlist", "allowlist": ["echo"]}})), true);
    let sb = ocadox_core::sandbox::Sandbox::new(e.cfg.clone(), e.governor.clone(), e.approvals.clone(), e.bus.clone(), "t".into());
    let (out, denied) = sb.command("echo hi", 10, false).await;
    assert!(!denied);
    assert_eq!(out.out.trim(), "hi");

    let approvals = e.approvals.clone();
    let h = tokio::spawn(async move { sb.command("rm -rf nothing-here", 10, false).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let id = approvals.pending.lock().unwrap().keys().next().cloned().expect("should be waiting");
    approvals.answer(&id, false, false);
    let (_, denied) = h.await.unwrap();
    assert!(denied);
}

#[test]
fn localbench_import_maps_and_averages() {
    let ws = tmp_repo();
    let f = format!("{ws}/bench.json");
    std::fs::write(&f, json!([
        {"model": "coder-24b", "category": "humaneval", "score": 0.8},
        {"model": "coder-24b", "category": "mbpp", "score": 0.9, "tok_s": 40},
        {"model": "coder-24b", "category": "poetry", "score": 50}
    ]).to_string()).unwrap();
    let cfg = demo_cfg(&ws, json!({}));
    let r = localbench::import(std::path::Path::new(&f), &cfg.state_dir()).unwrap();
    assert_eq!(r.scores["coder-24b"]["skills"]["code"], json!(85.0));
    assert_eq!(r.scores["coder-24b"]["tok_s"], json!(40.0));
    assert_eq!(r.unmapped, vec!["poetry".to_string()]);
    assert_eq!(demo_cfg(&ws, json!({})).model("coder-24b").unwrap().skills["code"], 85.0, "config merges imported scores");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn end_to_end_plan_route_fail_fix_pass_merge() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}})), true);
    let id = e.start_run("add a greeting module").unwrap()["runId"].as_str().unwrap().to_string();
    let run: Arc<Run> = e.runs.lock().unwrap()[0].clone();
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while !["done", "failed", "stopped"].contains(&run.state().as_str()) {
        assert!(std::time::Instant::now() < deadline, "timed out in state {}", run.state());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
    assert_eq!(run.attempt.load(std::sync::atomic::Ordering::SeqCst), 1, "one fix round");
    assert!(std::path::Path::new(&run.sandbox.root()).join("ocadox-demo/NOTES.md").is_file());
    assert!(!std::path::Path::new(&ws).join("ocadox-demo/NOTES.md").exists(), "main checkout untouched before merge");
    let m = e.call("merge", vec![json!(id)]).await.unwrap();
    assert_eq!(m["ok"], json!(true), "{m}");
    assert!(std::path::Path::new(&ws).join("ocadox-demo/NOTES.md").is_file(), "merged");
    e.call("discard", vec![json!(id)]).await.unwrap();
}

#[tokio::test]
async fn routing_skips_missing_offline_and_turned_off_models() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"pins": {"vision": "eyes-7b"}})), true);
    e.availability.write().unwrap().insert("coder-24b".into(), "missing".into());
    assert_ne!(e.router.route("code").unwrap().model, "coder-24b", "missing model must not be picked");

    e.availability.write().unwrap().insert("eyes-7b".into(), "offline".into());
    let r = e.router.route("vision").unwrap();
    assert_ne!(r.model, "eyes-7b", "offline pin falls through");
    assert!(r.reason.contains("isn't available"), "{}", r.reason);

    e.call("setEnabled", vec![json!("reasoner-14b"), json!(false)]).await.unwrap();
    assert_eq!(e.availability.read().unwrap()["reasoner-14b"], "disabled");
    assert_ne!(e.router.route("reason").unwrap().model, "reasoner-14b");
}

#[test]
fn model_names_match_ollama_tags() {
    use ocadox_core::engine::has_model;
    let listed = vec!["glm-4.7-flash:latest".to_string(), "qwen3.6:27b-coding".to_string()];
    assert!(has_model(&listed, "glm-4.7-flash"));
    assert!(has_model(&listed, "qwen3.6:27b-coding"));
    assert!(!has_model(&listed, "qwen3.6:27b"));
    assert!(has_model(&["*".to_string()], "anything"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_steps_are_screenshotted_reviewed_and_fixed() {
    let cfg0 = ocadox_core::config::LookSpec::default();
    if ocadox_core::look::find_browser(&cfg0).is_none() {
        eprintln!("skipping: no Chrome, Chromium or Edge installed");
        return;
    }
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "checker": {"commands": []}})), true);
    let mut rx = e.bus.subscribe();
    e.start_run("build a landing page").unwrap();
    let run: Arc<Run> = e.runs.lock().unwrap()[0].clone();
    let mut looks = vec![];
    let deadline = std::time::Instant::now() + Duration::from_secs(150);
    while !["done", "failed", "stopped"].contains(&run.state().as_str()) {
        assert!(std::time::Instant::now() < deadline, "timed out in state {}", run.state());
        while let Ok(ev) = rx.try_recv() {
            if ev["type"] == "look" {
                looks.push(ev);
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
    assert_eq!(looks.len(), 2, "one look that finds problems, one after the fix");
    assert_eq!(looks[0]["ok"], json!(false));
    assert!(looks[0]["image"].as_str().unwrap().starts_with("data:image/png;base64,"));
    assert_eq!(looks[1]["ok"], json!(true));
    let page = std::fs::read_to_string(std::path::Path::new(&run.sandbox.root()).join("ocadox-demo/index.html")).unwrap();
    assert!(page.contains("font-size:44px"), "the coder applied the fix");
}

async fn wait_done(run: &Arc<Run>) {
    let deadline = std::time::Instant::now() + Duration::from_secs(150);
    while run.receipt.lock().unwrap().is_none() || run.active() {
        assert!(std::time::Instant::now() < deadline, "timed out in state {}", run.state());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receipt_doubts_and_task_log() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto"}, "look": {"enabled": false}})), true);
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    assert_eq!(run.state(), "done");
    let r = run.receipt.lock().unwrap().clone().unwrap();
    assert!(r["tokens_out"].as_u64().unwrap() > 0);
    assert!(r["cloud_cost"].as_f64().unwrap() > 0.0);
    // The demo coder is "unsure" about its return line.
    let flagged = e.flagged(&run);
    assert!(flagged["ocadox-demo/main.rs"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("return")), "{flagged}");
    assert_eq!(ocadox_core::bench::tasks(&e, 10).len(), 1, "finished task is logged for replays");
    assert!(std::path::Path::new(&ws).join(".ocadox/transcripts").join(&run.id).join("s2.json").is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tournament_picks_and_applies_a_winner() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto"}, "look": {"enabled": false}, "checker": {"commands": []}, "tournament": {"enabled": true, "size": 2}})), true);
    let mut rx = e.bus.subscribe();
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
    let mut winners = vec![];
    while let Ok(ev) = rx.try_recv() {
        if ev["type"] == "tournament" && ev["state"] == "winner" {
            winners.push(ev["model"].as_str().unwrap().to_string());
        }
    }
    assert!(!winners.is_empty());
    assert_eq!(winners[0], "reasoner-14b", "the demo judge picks attempt 2");
    let wt = Command::new("git").args(["worktree", "list"]).current_dir(&ws).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&wt.stdout).lines().count(), 2, "contestant worktrees are cleaned up");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn night_shift_trains_benchmarks_and_promotes() {
    let ws = tmp_repo();
    let mut raw: Value = serde_json::from_str(DEMO).unwrap();
    for m in raw["models"].as_array_mut().unwrap() {
        if m["id"] == "coder-24b" {
            m["train"] = json!({"hf_base": "example/coder", "skills": ["code"]});
        }
    }
    raw["sandbox"] = json!({"approval": "auto"});
    raw["look"] = json!({"enabled": false});
    raw["night"] = json!({"min_examples": 1, "bench_tasks": 1, "train_command": "mkdir -p {out}", "convert_command": "touch {out}"});
    let e = Engine::new(Config::from_json(raw, None, Some(&ws)).unwrap(), true);

    // One real task, merged: its code steps become verified examples.
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    assert_eq!(run.state(), "done");
    assert_eq!(e.call("merge", vec![json!(run.id)]).await.unwrap()["ok"], json!(true));

    let summary = ocadox_core::nightshift::run_once(&e).await.unwrap();
    let rep = &summary["reports"][0];
    assert!(rep["examples"].as_u64().unwrap() >= 1, "{summary}");
    assert_eq!(rep["result"], json!("promoted"), "{summary}");
    assert!(rep["new_score"].as_f64().unwrap() > rep["old_score"].as_f64().unwrap());
    let cfg = e.cfg.read().unwrap();
    let night = cfg.model("coder-24b-night1").expect("new model in the lineup");
    assert_eq!(night.trained_from.as_deref(), Some("coder-24b"));
    assert!(night.skills["code"] > cfg.model("coder-24b").unwrap().skills["code"], "routing now prefers it");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn design_brief_and_visual_tournament_you_pick() {
    let cfg0 = ocadox_core::config::LookSpec::default();
    if ocadox_core::look::find_browser(&cfg0).is_none() {
        eprintln!("skipping: no Chrome, Chromium or Edge installed");
        return;
    }
    let ws = tmp_repo();
    let e = Engine::new(
        demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "checker": {"commands": []}, "tournament": {"enabled": true, "size": 2, "pick": "you"}})),
        true,
    );
    // A brief and one reference image, through the same API the app uses.
    e.call("setDesign", vec![json!("# Brief\n- Accent: #7fe0c8\n- Left-aligned")]).await.unwrap();
    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let d = e.call("addDesignImage", vec![json!("ref.png"), json!(png)]).await.unwrap();
    assert_eq!(d["images"].as_array().unwrap().len(), 1);
    assert!(e.call("addDesignImage", vec![json!("evil.sh"), json!(png)]).await.is_err());

    let mut rx = e.bus.subscribe();
    let run = e.start_run_at("build a pricing page", None, false).unwrap();
    let mut pages = None;
    let mut winner = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(200);
    while run.receipt.lock().unwrap().is_none() || run.active() {
        assert!(std::time::Instant::now() < deadline, "timed out in state {}", run.state());
        while let Ok(ev) = rx.try_recv() {
            if ev["type"] == "tournament" && ev["state"] == "pages" {
                assert_eq!(ev["choose"], json!(true));
                assert_eq!(ev["suggested"], json!(2), "the reviewer prefers page 2");
                // You overrule it.
                e.call("pickEntrant", vec![json!(run.id), ev["stepId"].clone(), json!(1)]).await.unwrap();
                pages = Some(ev);
            } else if ev["type"] == "tournament" && ev["state"] == "winner" && winner.is_none() {
                winner = Some(ev);
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
    let pages = pages.expect("the pages were compared");
    assert_eq!(pages["pages"].as_array().unwrap().len(), 2);
    let winner = winner.unwrap();
    assert_eq!(winner["why"], json!("You picked it"));
    assert_eq!(winner["model"], pages["pages"][0]["model"]);
    let page = std::fs::read_to_string(std::path::Path::new(&run.sandbox.root()).join("ocadox-demo/index.html")).unwrap();
    assert!(page.contains("#7fe0c8"), "the coder followed the brief's accent");
    assert!(!run.look_scores.lock().unwrap().is_empty(), "the page got a look score");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_review_instructions_ask_and_follow_up() {
    let ws = tmp_repo();
    std::fs::write(std::path::Path::new(&ws).join("AGENTS.md"), "Run tests with: make test-zebra\n").unwrap();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}})), true);
    e.call("addLesson", vec![json!("Use four spaces, never tabs")]).await.unwrap();

    // Review: send the plan back once, then approve an edited version.
    let run = e.start_run_opts("add a greeting module", ocadox_core::engine::RunOpts { review: true, ..Default::default() }).unwrap();
    let wait_state = |r: Arc<Run>, st: &'static str| async move {
        for _ in 0..600 {
            if r.state() == st {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never reached {st}, stuck in {}", r.state());
    };
    wait_state(run.clone(), "review").await;
    assert_eq!(run.board.lock().unwrap().steps.len(), 4);
    e.call("replan", vec![json!(run.id), json!("skip the changelog step")]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    wait_state(run.clone(), "review").await;
    assert_eq!(run.board.lock().unwrap().steps.len(), 3, "the planner dropped the changelog step");
    let steps: Vec<Value> = run.board.lock().unwrap().steps.iter().map(|s| json!({"id": s.id, "goal": s.goal, "kind": s.kind, "files": s.files})).collect();
    let mut edited = steps.clone();
    edited[1]["goal"] = json!("Write the main module with a friendly greeting");
    edited.remove(2);
    e.call("approvePlan", vec![json!(run.id), json!(edited)]).await.unwrap();
    wait_done(&run).await;
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
    let goals: Vec<String> = run.board.lock().unwrap().steps.iter().map(|s| s.goal.clone()).collect();
    assert_eq!(goals.len(), 2);
    assert!(goals[1].contains("friendly greeting"));

    // Every step saw AGENTS.md and the lesson.
    let dir = std::path::Path::new(&ws).join(".ocadox/transcripts").join(&run.id);
    let t = std::fs::read_to_string(dir.join("s2.json")).unwrap();
    assert!(t.contains("make test-zebra") && t.contains("four spaces"), "instructions and lessons reach the prompt");

    // Follow up: continues the branch, diff shows both runs' work.
    let next = e.follow_up(&run, "also add a README for the module").await.unwrap();
    wait_done(&next).await;
    assert_eq!(next.state(), "done", "{:?}", next.error.lock().unwrap());
    let diff = next.sandbox.diff().await;
    assert!(diff.contains("ocadox-demo/main.rs"), "the first run's changes are still in the diff");
    assert!(e.runs.lock().unwrap().iter().all(|r| r.id != run.id), "the old run is retired");

    // Ask: an answer, no task logged, nothing left to merge.
    let tasks_before = std::fs::read_to_string(std::path::Path::new(&ws).join(".ocadox/tasks.jsonl")).unwrap_or_default().lines().count();
    let mut rx = e.bus.subscribe();
    let q = e.start_run_opts("where does the greeting code live?", ocadox_core::engine::RunOpts { mode: Some("ask".into()), ..Default::default() }).unwrap();
    wait_done(&q).await;
    assert_eq!(q.state(), "done");
    let mut answer = None;
    while let Ok(ev) = rx.try_recv() {
        if ev["type"] == "answer" {
            answer = ev["text"].as_str().map(String::from);
        }
    }
    assert!(answer.unwrap().contains("ocadox-demo/"));
    let tasks_after = std::fs::read_to_string(std::path::Path::new(&ws).join(".ocadox/tasks.jsonl")).unwrap_or_default().lines().count();
    assert_eq!(tasks_before, tasks_after, "questions aren't logged as replayable tasks");
    assert!(!q.sandbox.is_worktree(), "the question's worktree is cleaned up");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_search_and_symbols() {
    let ws = tmp_repo();
    let p = std::path::Path::new(&ws);
    std::fs::create_dir_all(p.join("src")).unwrap();
    std::fs::write(p.join("src/auth.py"), "def check_password(user, attempt):\n    return hash_pw(attempt) == user.password_hash\n\ndef hash_pw(s):\n    return s[::-1]\n").unwrap();
    std::fs::write(p.join("src/page.py"), "from auth import check_password\n\ndef render_home():\n    return '<h1>home</h1>'\n").unwrap();
    // Keywords only, then with (demo) embeddings blended in.
    for embed in [Value::Null, json!("demo-embed")] {
        let e = Engine::new(demo_cfg(&ws, json!({"search": {"embed_model": embed}})), true);
        let hits = e.call("findCode", vec![json!("where is the password checked")]).await.unwrap();
        assert_eq!(hits[0]["path"], json!("src/auth.py"), "{hits}");
    }
    let cache = p.join(".ocadox/index");
    let out = ocadox_core::symbols::find_symbol(&ws, Some(&cache), "check_password");
    assert!(out.contains("src/auth.py:1"), "{out}");
    assert!(out.contains("src/page.py:1"), "the import is a use: {out}");
    assert!(cache.join("symbols.json").exists());
    assert!(cache.join("embeddings.json").exists());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_commands_and_queue() {
    let ws = tmp_repo();
    std::fs::create_dir_all(std::path::Path::new(&ws).join(".ocadox/commands")).unwrap();
    std::fs::write(std::path::Path::new(&ws).join(".ocadox/commands/greet.md"), "Add a greeting module for $ARGUMENTS").unwrap();
    let e = Engine::new(
        demo_cfg(
            &ws,
            json!({
                "sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []},
                "hooks": {"after_edit": ["echo {file} >> .edited"], "after_step": ["touch .stepped"], "before_command": ["case {command} in *status*) exit 0;; *) echo nope; exit 1;; esac"], "after_run": ["echo {state} > /tmp/ocadox-after-run-$(basename $PWD)"]},
                "parallel_runs": 1
            }),
        ),
        true,
    );
    let mut rx = e.bus.subscribe();
    // A custom command expands; a second run waits in the queue.
    let a = e.start_run_opts("/greet the demo", Default::default()).unwrap();
    assert!(a.task.starts_with("Add a greeting module for the demo"));
    let b = e.start_run_opts("add a greeting module", Default::default()).unwrap();
    let mut saw_queued = false;
    for _ in 0..200 {
        // Whichever got the slot first, the other waits.
        if b.state() == "queued" || a.state() == "queued" {
            saw_queued = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(saw_queued, "one run waits for the other");
    wait_done(&a).await;
    wait_done(&b).await;
    assert_eq!(a.state(), "done", "{:?}", a.error.lock().unwrap());
    assert_eq!(b.state(), "done", "{:?}", b.error.lock().unwrap());
    let root = std::path::Path::new(&a.sandbox.root()).to_path_buf();
    let edited = std::fs::read_to_string(root.join(".edited")).unwrap_or_default();
    assert!(edited.contains("ocadox-demo/main.rs"), "after_edit got the file: {edited}");
    assert!(root.join(".stepped").exists());
    let mut blocked = false;
    while let Ok(ev) = rx.try_recv() {
        if ev["type"] == "hook" && ev["point"] == "before_command" && ev["ok"] == false {
            blocked = true;
        }
    }
    let _ = blocked; // The demo models only run `git status`, which the hook allows.
    assert!(e.start_run_opts("/nope", Default::default()).is_err(), "unknown commands are refused");
    let list = e.call("commands", vec![]).await.unwrap();
    assert!(list.as_array().unwrap().iter().any(|c| c["name"] == "review" && c["mode"] == "ask"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_doctor_and_tune() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    e.start();
    e.refresh_availability().await;
    let report = ocadox_core::doctor::run(&e, &[], |_| {}).await.unwrap();
    let by: std::collections::HashMap<String, Value> = report["models"].as_array().unwrap().iter().map(|r| (r["model"].as_str().unwrap().to_string(), r.clone())).collect();
    assert_eq!(by["coder-24b"]["tool_calls"], "clean");
    assert_eq!(by["quick-1.5b"]["tool_calls"], "needs repair", "{}", by["quick-1.5b"]);
    assert!(std::path::Path::new(&ws).join(".ocadox/doctor.json").exists());
    // Nothing to tune for demo backends.
    assert_eq!(ocadox_core::tune::write(&e.cfg.read().unwrap())["files"].as_array().unwrap().len(), 0);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diagnostics_and_budget() {
    let ws = tmp_repo();
    let e = Engine::new(
        demo_cfg(&ws, json!({"sandbox": {"approval": "auto"}, "look": {"enabled": false}, "checker": {"commands": []}, "diagnostics": {"commands": {"rs": "echo boom-in-{file}; exit 1"}}})),
        true,
    );
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    let t = std::fs::read_to_string(std::path::Path::new(&ws).join(".ocadox/transcripts").join(&run.id).join("s2.json")).unwrap();
    assert!(t.contains("Errors right after your edit") && t.contains("boom-in-"), "diagnostics reach the model");

    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto"}, "look": {"enabled": false}, "budget": {"max_tokens": 50}})), true);
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    assert_eq!(run.state(), "failed");
    assert!(run.error.lock().unwrap().clone().unwrap_or_default().contains("tokens"), "a budget stops the run with a reason");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_some_changes_and_complete() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}})), true);
    e.start();
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    let files = e.call("hunks", vec![json!(run.id)]).await.unwrap();
    let paths: Vec<&str> = files.as_array().unwrap().iter().filter_map(|f| f["path"].as_str()).collect();
    assert!(paths.contains(&"ocadox-demo/main.rs") && paths.contains(&"ocadox-demo/CHANGELOG.md"), "{paths:?}");
    let r = e.call("mergeHunks", vec![json!(run.id), json!([["ocadox-demo/main.rs", 0]])]).await.unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let p = std::path::Path::new(&ws);
    assert!(p.join("ocadox-demo/main.rs").exists(), "the picked file is in the project");
    assert!(!p.join("ocadox-demo/CHANGELOG.md").exists(), "the rest is left out");
    let staged = Command::new("git").args(["diff", "--cached", "--name-only"]).current_dir(&ws).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&staged.stdout).trim(), "ocadox-demo/main.rs");

    // Autocomplete uses a model that's already loaded.
    for _ in 0..100 {
        if !e.scheduler.resident().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let c = e.call("complete", vec![json!({"prefix": "pub fn add", "suffix": "\n"})]).await.unwrap();
    assert!(c["text"].as_str().unwrap().contains("a + b"), "{c}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn github_issue_pr_and_review() {
    use std::os::unix::fs::PermissionsExt;
    let ws = tmp_repo();
    let p = std::path::Path::new(&ws);
    // A local stand-in for GitHub: a bare repo as origin, and a fake gh.
    let bare = p.with_extension("github-origin.git");
    assert!(Command::new("git").args(["init", "-q", "--bare", bare.to_str().unwrap()]).status().unwrap().success());
    assert!(Command::new("git").args(["remote", "add", "origin", bare.to_str().unwrap()]).current_dir(&ws).status().unwrap().success());
    let bin = p.with_extension("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = p.with_extension("ghlog");
    let script = format!(
        r#"#!/bin/bash
echo "$@" >> {log}
case "$1 $2" in
  "auth status") exit 0;;
  "issue view") echo '{{"number": 12, "title": "Add a greeting", "body": "Please add a greeting module.", "url": "u", "comments": [{{"author": {{"login": "ken"}}, "body": "Put it in ocadox-demo"}}], "labels": []}}';;
  "pr create") echo "https://github.com/x/y/pull/7";;
  "pr view") echo '{{"number": 7, "title": "Greeting", "body": "Adds it", "url": "u", "baseRefName": "main", "headRefName": "feat"}}';;
  "pr diff") printf 'diff --git a/x b/x\n+hello\n';;
  "pr review") exit 0;;
esac
"#,
        log = log.display()
    );
    std::fs::write(bin.join("gh"), script).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    std::env::set_var("PATH", &path);

    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}})), true);
    let st = ocadox_core::github::status(&e).await;
    assert_eq!(st["ok"], true, "{st}");
    let run = ocadox_core::github::from_issue(&e, "12", Default::default()).await.unwrap();
    assert!(run.task.contains("Resolve GitHub issue #12") && run.task.contains("Put it in ocadox-demo"));
    wait_done(&run).await;
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
    let pr = ocadox_core::github::open_pr(&e, &run).await.unwrap();
    assert_eq!(pr["url"], "https://github.com/x/y/pull/7");
    let branch = pr["branch"].as_str().unwrap();
    let remote = Command::new("git").args(["ls-remote", "origin", branch]).current_dir(&ws).output().unwrap();
    assert!(!remote.stdout.is_empty(), "the PR branch was pushed");
    let commits = Command::new("git").args(["--git-dir", bare.to_str().unwrap(), "rev-list", "--count", branch]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&commits.stdout).trim(), "2", "one squashed commit on top of the base");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("pr create") && logged.contains("Closes #12"));

    let review = ocadox_core::github::review_pr(&e, "7").await.unwrap();
    assert_eq!(review.mode, "ask");
    wait_done(&review).await;
    assert_eq!(review.state(), "done");
    ocadox_core::github::post_review(&e, &review).await.unwrap();
    assert!(std::fs::read_to_string(&log).unwrap().contains("pr review 7 --comment"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_tool_clicks_types_and_sees_errors() {
    let Some(b) = ocadox_core::look::find_browser(&Default::default()) else {
        eprintln!("skipping: no Chrome, Chromium or Edge installed");
        return;
    };
    let ws = tmp_repo();
    std::fs::write(
        std::path::Path::new(&ws).join("form.html"),
        r#"<!doctype html><html><head><title>Sign up</title></head><body>
<input id="email"><button id="go" onclick="document.getElementById('out').textContent = 'Thanks, ' + document.getElementById('email').value">Sign up</button>
<p id="out"></p><img src="missing.png">
<script>console.error('analytics failed to load'); document.getElementById('email').addEventListener('keydown', e => { if (e.key === 'Enter') document.getElementById('out').textContent = 'Enter pressed'; });</script>
</body></html>"#,
    )
    .unwrap();
    let args: serde_json::Map<String, Value> = serde_json::from_value(json!({"actions": [
        {"open": "form.html"}, {"type": ["#email", "ada@example.com"]}, {"click": "#go"}, {"text": "#out"},
        {"click": "#email"}, {"press": "Enter"}, {"text": "#out"}
    ]}))
    .unwrap();
    let out = ocadox_core::browser::tool(Some(b), &ws, &args).await.unwrap();
    assert!(out.contains("opened form.html (title: Sign up)"), "{out}");
    assert!(out.contains("text of #out: Thanks, ada@example.com"), "{out}");
    assert!(out.contains("text of #out: Enter pressed"), "{out}");
    assert!(out.contains("analytics failed to load"), "console errors are reported: {out}");
    assert!(out.contains("missing.png") || out.contains("ERR_FILE_NOT_FOUND") || out.contains("Failed to load"), "failed loads are reported: {out}");
    let bad: serde_json::Map<String, Value> = serde_json::from_value(json!({"actions": [{"open": "https://example.com"}]})).unwrap();
    let out = ocadox_core::browser::tool(ocadox_core::look::find_browser(&Default::default()), &ws, &bad).await.unwrap();
    assert!(out.contains("only opens local pages"), "{out}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn look_clicks_through_flows() {
    if ocadox_core::look::find_browser(&Default::default()).is_none() {
        eprintln!("skipping: no Chrome, Chromium or Edge installed");
        return;
    }
    let ws = tmp_repo();
    let e = Engine::new(
        demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "checker": {"commands": []}, "look": {"enabled": true, "max_rounds": 1, "mobile": true, "flows": [{"name": "say hello", "steps": [{"click": "button"}, {"shot": "after the click"}]}]}})),
        true,
    );
    let mut rx = e.bus.subscribe();
    let run = e.start_run_at("build a contact page", None, false).unwrap();
    wait_done(&run).await;
    let mut look = None;
    while let Ok(ev) = rx.try_recv() {
        if ev["type"] == "look" {
            look = Some(ev);
        }
    }
    let look = look.expect("the page was looked at");
    let flows = look["flows"].as_array().unwrap();
    assert!(flows[0].as_str().unwrap().contains("clicked button"), "{flows:?}");
    let shots: Vec<_> = std::fs::read_dir(std::path::Path::new(&ws).join(".ocadox/looks").join(&run.id)).unwrap().flatten().map(|f| f.file_name().to_string_lossy().to_string()).collect();
    assert!(shots.iter().any(|s| s.contains("phone")) && shots.iter().any(|s| s.contains("after-the-click")), "{shots:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_survive_a_restart() {
    let ws = tmp_repo();
    let cfg = || demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}}));
    let id = {
        let e = Engine::new(cfg(), true);
        let run = e.start_run_at("add a greeting module", None, false).unwrap();
        wait_done(&run).await;
        assert_eq!(run.state(), "done");
        run.id.clone()
    };
    // A run that was "working" when Ocadox closed.
    let p = std::path::Path::new(&ws).join(".ocadox/runs");
    // The finished run is saved in the background: give it a moment under load.
    let saved = p.join(format!("{id}.json"));
    for _ in 0..100 {
        if std::fs::read_to_string(&saved).map(|s| serde_json::from_str::<Value>(&s).is_ok()).unwrap_or(false) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut fake: Value = serde_json::from_str(&std::fs::read_to_string(&saved).unwrap()).unwrap();
    fake["id"] = json!("zz-interrupted");
    fake["state"] = json!("running");
    fake["sandbox"]["worktree"] = json!(false);
    std::fs::write(p.join("zz-interrupted.json"), fake.to_string()).unwrap();

    let e = Engine::new(cfg(), true);
    e.start();
    let back = e.runs.lock().unwrap().iter().find(|r| r.id == id).cloned().expect("the run came back");
    assert_eq!(back.state(), "done");
    assert!(back.sandbox.is_worktree());
    assert_eq!(back.board.lock().unwrap().steps.len(), 4);
    assert!(back.sandbox.diff().await.contains("ocadox-demo/main.rs"));
    let r = e.call("merge", vec![json!(id)]).await.unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let stopped = e.runs.lock().unwrap().iter().find(|r| r.id == "zz-interrupted").cloned().unwrap();
    assert_eq!(stopped.state(), "stopped");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_mode_blocks_and_reports() {
    let ws = tmp_repo();
    let mut cfg = demo_cfg(&ws, json!({"offline": true}));
    cfg.backends.push(serde_json::from_value(json!({"id": "cloud", "kind": "openai", "url": "https://api.example.com"})).unwrap());
    cfg.backends.push(serde_json::from_value(json!({"id": "lan", "kind": "ollama", "url": "http://192.168.1.50:11434"})).unwrap());
    let e = Engine::new(cfg, true);
    let cloud = e.scheduler.backends().into_iter().find(|b| b.0 == "cloud").unwrap().1;
    let err = cloud.list_models().await.unwrap_err().to_string();
    assert!(err.contains("only uses models on your own machines"), "{err}");
    let rep = e.call("network", vec![]).await.unwrap();
    let by: std::collections::HashMap<String, Value> = rep["backends"].as_array().unwrap().iter().map(|b| (b["id"].as_str().unwrap().to_string(), b.clone())).collect();
    assert_eq!(by["cloud"]["blocked"], true);
    assert_eq!(by["lan"]["blocked"], false, "your other machines are fine");
    match ocadox_core::github::from_issue(&e, "1", Default::default()).await {
        Err(err) => assert!(err.to_string().contains("Offline"), "{err}"),
        Ok(_) => panic!("GitHub should be off while offline"),
    }
    // Cloud model servers stay refused with offline mode off too.
    e.call("setOffline", vec![json!(false)]).await.unwrap();
    let err = cloud.list_models().await.unwrap_err().to_string();
    assert!(err.contains("only uses models on your own machines"), "{err}");
    let rep = e.call("network", vec![]).await.unwrap();
    assert!(rep["backends"].as_array().unwrap().iter().any(|b| b["id"] == "cloud" && b["blocked"] == true));
}

#[test]
fn cloud_backends_are_refused_in_the_config() {
    let ws = tmp_repo();
    let mut raw: Value = serde_json::from_str(DEMO).unwrap();
    raw["backends"].as_array_mut().unwrap().push(json!({"id": "cloud", "kind": "openai", "url": "https://api.openai.com/v1"}));
    let err = Config::from_json(raw.clone(), None, Some(&ws)).unwrap_err().to_string();
    assert!(err.contains("api.openai.com") && err.contains("own machines"), "{err}");
    for url in ["http://127.0.0.1:11434", "http://192.168.1.20:8080", "http://gpu-box.local:11434", "http://desktop.tail1234.ts.net:11434", "http://homeserver:1234"] {
        let mut r = serde_json::from_str::<Value>(DEMO).unwrap();
        r["backends"].as_array_mut().unwrap().push(json!({"id": "x", "kind": "ollama", "url": url}));
        assert!(Config::from_json(r, None, Some(&ws)).is_ok(), "{url} is yours");
    }
}

#[cfg(feature = "server")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn machines_have_their_own_budgets_and_nodes_add_themselves() {
    // A node on "another computer" (this one, on a spare port).
    let tokfile = std::env::temp_dir().join(format!("ocadox-node-{}", rand::random::<u32>()));
    std::fs::write(&tokfile, "t".repeat(40)).unwrap();
    let port = 17_000 + (rand::random::<u16>() % 2000);
    tokio::spawn(ocadox_core::server::node(port, tokfile.clone(), Default::default()));
    tokio::time::sleep(Duration::from_millis(800)).await;
    let s = ocadox_core::cluster::stats(&format!("http://127.0.0.1:{port}"), &"t".repeat(40)).await.unwrap();
    assert!(s["hostname"].as_str().is_some() && s["hw"].is_object(), "{s}");
    assert!(ocadox_core::cluster::stats(&format!("http://127.0.0.1:{port}"), "wrong").await.is_err());

    // Add it: needs a real config file.
    let ws = tmp_repo();
    let path = std::path::Path::new(&ws).join("ocadox.config.json");
    let mut raw: Value = serde_json::from_str(DEMO).unwrap();
    raw["sandbox"] = json!({"approval": "auto"});
    std::fs::write(&path, raw.to_string()).unwrap();
    let e = Engine::new(Config::load(&path, Some(&ws)).unwrap(), true);
    let added = e.call("addMachine", vec![json!(format!("127.0.0.1:{port}")), json!("t".repeat(40))]).await.unwrap();
    let id = added["id"].as_str().unwrap().to_string();
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(saved["machines"].as_array().unwrap().iter().any(|m| m["id"] == id.as_str()));
    assert!(saved["backends"].as_array().unwrap().iter().any(|b| b["machine"] == id.as_str() && b["url"] == "http://127.0.0.1:11434"));
    let st = e.call("machines", vec![]).await.unwrap();
    assert_eq!(st.as_array().unwrap().len(), 2);
    // Its GPU, CPU and RAM come through for the top bar, every few seconds.
    let mut ev = e.bus.subscribe();
    e.start();
    let row = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(x) = ev.recv().await {
                if x["type"] == "machines-hw" {
                    break x["machines"][0].clone();
                }
            }
        }
    })
    .await
    .expect("no machines-hw event");
    assert_eq!(row["id"], id.as_str());
    assert_eq!(row["online"], true, "{row}");
    assert!(row["hw"]["ram_total_gb"].as_f64().unwrap_or(0.0) > 0.0 && row["hw"]["cpu_count"].as_u64().unwrap_or(0) > 0, "{row}");
    e.call("removeMachine", vec![json!(id)]).await.unwrap();
    assert_eq!(e.call("machines", vec![]).await.unwrap().as_array().unwrap().len(), 1);

    // Budgets per machine: a model on an 8 GB box can't use the 3090's room.
    let mut cfg = demo_cfg(&ws, json!({"machines": [{"id": "box", "vram_gb": 8.0}]}));
    cfg.backends.push(serde_json::from_value(json!({"id": "boxsim", "kind": "mock", "url": "mock://", "machine": "box"})).unwrap());
    cfg.models.push(serde_json::from_value(json!({"id": "big@box", "backend": "boxsim", "model": "reasoner-14b", "file_gb": 9.0, "ctx": 16384, "skills": {"reason": 1}})).unwrap());
    cfg.models.push(serde_json::from_value(json!({"id": "small@box", "backend": "boxsim", "model": "quick-1.5b", "file_gb": 1.1, "ctx": 8192, "skills": {"fast": 1}})).unwrap());
    let e = Engine::new(cfg, true);
    let err = e.scheduler.acquire("big@box", None).await.unwrap_err().to_string();
    assert!(err.contains("on box"), "{err}");
    let before = e.scheduler.used();
    e.scheduler.acquire("small@box", None).await.unwrap();
    e.scheduler.release("small@box");
    assert_eq!(e.scheduler.used(), before, "the box's model doesn't use this machine's VRAM");
    assert!(e.scheduler.used_on("box") > 0.0);
    let _ = std::fs::remove_file(tokfile);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_machine_gets_work_when_the_fast_gpu_is_busy() {
    let ws = tmp_repo();
    // How the brain picks for "reason" with only this computer.
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    let local = e.router.route("reason").unwrap();
    let local_score = local.candidates[0].score;

    // A K80 machine with a model that scores better on paper.
    let mut cfg = demo_cfg(&ws, json!({"machines": [{"id": "k80", "vram_gb": 22.0, "speed": 0.2}]}));
    cfg.backends.push(serde_json::from_value(json!({"id": "k80sim", "kind": "mock", "url": "mock://", "machine": "k80"})).unwrap());
    cfg.models.push(serde_json::from_value(json!({"id": "thinker@k80", "backend": "k80sim", "model": "reasoner-14b", "file_gb": 9.0, "ctx": 8192, "skills": {"reason": local_score + 10.0}})).unwrap());
    let e = Engine::new(cfg, true);
    let r = e.router.route("reason").unwrap();
    assert_eq!(r.model, local.model, "the 3090 wins while it's free: {r:?}");
    assert!(r.candidates.iter().any(|c| c.model == "thinker@k80" && c.note.contains("slower machine")), "{r:?}");

    // The 3090 is busy: now the K80 takes the work.
    e.scheduler.acquire(&local.model, None).await.unwrap();
    let r = e.router.route("reason").unwrap();
    assert_eq!(r.model, "thinker@k80", "{r:?}");
    e.scheduler.release(&local.model);
    assert_eq!(e.router.route("reason").unwrap().model, local.model);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_machine_whose_gpu_dropped_off_gets_no_work() {
    let ws = tmp_repo();
    let mut cfg = demo_cfg(&ws, json!({"machines": [{"id": "k80", "vram_gb": 22.0, "speed": 0.2}], "local_gpu": false}));
    cfg.backends.push(serde_json::from_value(json!({"id": "k80sim", "kind": "mock", "url": "mock://", "machine": "k80"})).unwrap());
    cfg.models.push(serde_json::from_value(json!({"id": "worker@k80", "backend": "k80sim", "model": "reasoner-14b", "file_gb": 9.0, "ctx": 8192, "skills": {"reason": 60, "code": 60, "plan": 60, "write": 60, "fast": 60}})).unwrap());
    let e = Engine::new(cfg, true);
    e.refresh_availability().await;
    assert_eq!(e.router.route("reason").unwrap().model, "worker@k80");

    // Its node says nvidia-smi can't reach the GPU: no work goes there, and the app says why.
    let said = ocadox_core::hw::gpu::trouble_message("Unable to determine the device handle for GPU 0000:04:00.0: Unknown Error");
    e.machine_stats.lock().unwrap().insert("k80".into(), json!({"online": true, "stats": {"hw": {"gpu": null, "gpu_error": said}}}));
    e.refresh_availability().await;
    assert!(!e.router.usable("worker@k80"));
    assert!(e.router.route("reason").is_err());
    let st = e.call("state", vec![]).await.unwrap();
    let m = st["models"].as_array().unwrap().iter().find(|m| m["id"] == "worker@k80").unwrap().clone();
    assert_eq!((m["availability"].as_str(), m["machine"].as_str()), (Some("gpu-down"), Some("k80")));
    let row = e.call("machines", vec![]).await.unwrap()[1].clone();
    assert!(row["gpu_error"].as_str().unwrap().contains("restart the machine"), "{row}");

    // It answers again: work goes back.
    e.machine_stats.lock().unwrap().insert("k80".into(), json!({"online": true, "stats": {"hw": {"gpu": {"name": "Tesla K80"}}}}));
    e.refresh_availability().await;
    assert_eq!(e.router.route("reason").unwrap().model, "worker@k80");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn models_can_run_only_on_a_vps() {
    let ws = tmp_repo();
    // Without another machine there's nowhere else to run them.
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    let err = e.call("setModelsRunOn", vec![json!("elsewhere")]).await.unwrap_err().to_string();
    assert!(err.contains("Add your VPS"), "{err}");

    let mut cfg = demo_cfg(&ws, json!({"machines": [{"id": "vps", "vram_gb": 22.0, "speed": 0.2}]}));
    cfg.backends.push(serde_json::from_value(json!({"id": "vpssim", "kind": "mock", "url": "mock://", "machine": "vps"})).unwrap());
    cfg.models.push(serde_json::from_value(json!({"id": "worker@vps", "backend": "vpssim", "model": "reasoner-14b", "file_gb": 9.0, "ctx": 8192, "skills": {"reason": 40, "code": 40, "plan": 40, "write": 40, "fast": 40}})).unwrap());
    let e = Engine::new(cfg, true);
    let local = e.router.route("reason").unwrap().model;
    assert_ne!(local, "worker@vps");

    // Only the VPS: every kind of step goes there, and this GPU is left alone.
    let st = e.call("setModelsRunOn", vec![json!("elsewhere")]).await.unwrap();
    assert_eq!(st[0]["models_run_on"], "elsewhere");
    for skill in ["reason", "code", "plan", "fast"] {
        assert_eq!(e.router.route(skill).unwrap().model, "worker@vps", "{skill}");
    }
    assert!(!e.router.usable(&local));
    // No "slower than this computer" when this computer isn't in the race.
    assert!(!e.router.route("reason").unwrap().candidates[0].note.contains("slower"));

    // Only this computer: the VPS is kept but not used.
    let st = e.call("setModelsRunOn", vec![json!("here")]).await.unwrap();
    assert_eq!(st[0]["models_run_on"], "here");
    assert!(!e.router.usable("worker@vps"));
    assert_eq!(e.router.route("reason").unwrap().model, local);

    // Both again.
    let st = e.call("setModelsRunOn", vec![json!("both")]).await.unwrap();
    assert_eq!(st[0]["models_run_on"], "both");
    assert!(e.router.usable("worker@vps") && e.router.usable(&local));
    assert!(e.call("setModelsRunOn", vec![json!("mars")]).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chats_remember_the_conversation() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto"}, "look": {"enabled": false}, "checker": {"commands": []}})), true);
    e.start();
    let wait = |id: String| {
        let e = e.clone();
        async move {
            for _ in 0..600 {
                let t = e.call("thread", vec![json!(id)]).await.unwrap();
                let last = t["turns"].as_array().unwrap().last().cloned().unwrap();
                if last["answer"].is_string() && !matches!(last["state"].as_str(), Some("queued" | "planning" | "running" | "checking" | "fixing")) {
                    return t;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("the chat didn't finish");
        }
    };
    // A new chat, then a second question in it.
    let r = e.call("threadSend", vec![json!(""), json!("What does this project do?"), json!("ask")]).await.unwrap();
    let tid = r["thread"].as_str().unwrap().to_string();
    assert_eq!(r["title"], "What does this project do?");
    let t = wait(tid.clone()).await;
    assert!(t["turns"][0]["answer"].as_str().map(|a| !a.is_empty()).unwrap_or(false), "{t}");
    let r2 = e.call("threadSend", vec![json!(tid), json!("And how is it tested?"), json!("ask")]).await.unwrap();
    let run = e.call("state", vec![]).await.unwrap()["runs"].as_array().unwrap().iter().find(|x| x["id"] == r2["runId"]).cloned().unwrap();
    assert!(run["task"].as_str().unwrap().contains("Our conversation so far") && run["task"].as_str().unwrap().contains("You: What does this project do?"), "{run}");
    let t = wait(tid.clone()).await;
    assert_eq!(t["turns"].as_array().unwrap().len(), 2);
    assert_eq!(t["turns"][1]["text"], "And how is it tested?");

    // Work, then more work on it: the second continues the first.
    let d1 = e.call("threadSend", vec![json!(tid), json!("add a greeting module"), json!("do")]).await.unwrap();
    let t = wait(tid.clone()).await;
    assert!(matches!(t["turns"][2]["state"].as_str(), Some("done" | "review")), "{t}");
    let d2 = e.call("threadSend", vec![json!(tid), json!("now add a farewell too"), json!("do")]).await.unwrap();
    assert_ne!(d1["runId"], d2["runId"]);
    let run = e.call("state", vec![]).await.unwrap()["runs"].as_array().unwrap().iter().find(|x| x["id"] == d2["runId"]).cloned().unwrap();
    assert_eq!(run["source"], "follow-up", "{run}");
    wait(tid.clone()).await;

    // Pictures a run made can be shown in the chat; nothing else can be read.
    let rid = d2["runId"].as_str().unwrap();
    let run = e.call("state", vec![]).await.unwrap()["runs"].as_array().unwrap().iter().find(|x| x["id"] == rid).cloned().unwrap();
    let root = std::path::PathBuf::from(run["root"].as_str().unwrap());
    std::fs::write(root.join("dot.png"), [0x89, b'P', b'N', b'G']).unwrap();
    let f = e.call("runFile", vec![json!(rid), json!("dot.png")]).await.unwrap();
    assert_eq!((f["mime"].as_str(), f["data"].as_str()), (Some("image/png"), Some("iVBORw==")));
    assert!(e.call("runFile", vec![json!(rid), json!("README.md")]).await.is_err());
    assert!(e.call("runFile", vec![json!(rid), json!("../../../../etc/hostname.png")]).await.is_err());

    // The list, renaming, deleting.
    let list = e.call("threads", vec![]).await.unwrap();
    assert_eq!(list[0]["id"], tid.as_str());
    assert_eq!(list[0]["turns"], 4);
    e.call("threadRename", vec![json!(tid), json!("Greetings")]).await.unwrap();
    assert_eq!(e.call("thread", vec![json!(tid)]).await.unwrap()["title"], "Greetings");
    assert!(e.call("thread", vec![json!("../etc")]).await.is_err());
    assert!(e.call("threadSend", vec![json!(tid), json!("x"), json!("dance")]).await.is_err());
    e.call("threadDelete", vec![json!(tid)]).await.unwrap();
    assert!(e.call("threads", vec![]).await.unwrap().as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_steps_run_in_parallel() {
    let ws = tmp_repo();
    let e = Engine::new(
        demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}, "parallel_steps": 2, "governor": {"max_concurrency": 2, "vram_budget_gb": 23, "temp_limit_c": 90, "pause_when_running": []}})),
        true,
    );
    let mut rx = e.bus.subscribe();
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
    let mut parallel_note = None;
    let mut working_at_once = 0;
    let mut working = std::collections::HashSet::new();
    while let Ok(ev) = rx.try_recv() {
        if ev["type"] == "note" && ev["text"].as_str().unwrap_or("").contains("alongside") {
            parallel_note = ev["text"].as_str().map(String::from);
        }
        if ev["type"] == "step" {
            let id = ev["step"]["id"].as_str().unwrap_or("").to_string();
            if ev["step"]["status"] == "working" {
                working.insert(id);
            } else {
                working.remove(&id);
            }
            working_at_once = working_at_once.max(working.len());
        }
    }
    assert!(parallel_note.is_some(), "two steps were paired");
    assert!(working_at_once >= 2, "two steps were working at the same time");
    let steps = run.board.lock().unwrap().steps.clone();
    assert!(steps.iter().all(|s| s.status == "done"), "{:?}", steps.iter().map(|s| (&s.id, &s.status)).collect::<Vec<_>>());
    let diff = run.sandbox.diff().await;
    for f in ["ocadox-demo/main.rs", "ocadox-demo/main_test.rs", "ocadox-demo/CHANGELOG.md"] {
        assert!(diff.contains(f), "{f} is in the run's changes");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brain_pack_round_trip() {
    let mk = |patch: Value, drop_models: bool| {
        let ws = tmp_repo();
        let path = std::path::Path::new(&ws).join("ocadox.config.json");
        let mut raw: Value = serde_json::from_str(DEMO).unwrap();
        if drop_models {
            raw["models"] = json!([raw["models"][0].clone()]);
        }
        for (k, v) in patch.as_object().unwrap() {
            raw[k] = v.clone();
        }
        std::fs::write(&path, raw.to_string()).unwrap();
        let e = Engine::new(Config::load(&path, Some(&ws)).unwrap(), true);
        (ws, e)
    };
    // The sender: lessons, a command, a brief with an image, scores, and a trained adapter.
    let (ws_a, a) = mk(json!({}), false);
    let pa = std::path::Path::new(&ws_a);
    a.call("addLesson", vec![json!("Use tabs in Makefiles")]).await.unwrap();
    std::fs::create_dir_all(pa.join(".ocadox/commands")).unwrap();
    std::fs::write(pa.join(".ocadox/commands/ship.md"), "mode: ask\nIs this ready to ship? $ARGUMENTS").unwrap();
    a.call("setDesign", vec![json!("# Brief\n- Accent: #ff9db5")]).await.unwrap();
    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    a.call("addDesignImage", vec![json!("ref.png"), json!(png)]).await.unwrap();
    std::fs::write(pa.join(".ocadox/scores.json"), r#"{"coder-24b": {"skills": {"code": 91}}}"#).unwrap();
    let gguf = pa.join("adapter.gguf");
    std::fs::write(&gguf, b"GGUF-fake-adapter").unwrap();
    let mut night = a.model("coder-24b").unwrap();
    night.id = "coder-24b-night1".into();
    night.trained_from = Some("coder-24b".into());
    night.adapter_file = Some(gguf.to_string_lossy().into());
    a.add_model(night);
    let out = a.call("packExport", vec![json!("Demo pack"), json!("for testing"), json!({})]).await.unwrap();
    let file = out["path"].as_str().unwrap().to_string();
    assert_eq!(out["contents"]["adapters"], 1, "{out}");

    // The receiver has only one model and nothing else.
    let (ws_b, b) = mk(json!({}), true);
    let prev = b.call("packPreview", vec![json!(file)]).await.unwrap();
    assert_eq!(prev["name"], "Demo pack");
    let r = b.call("packImport", vec![json!(file), json!({})]).await.unwrap();
    assert!(r["models_added"].as_array().unwrap().len() >= 3, "{r}");
    assert_eq!(r["adapters_added"], json!(["coder-24b-night1"]), "{r}");
    assert!(b.model("coder-24b-night1").is_ok());
    let pb = std::path::Path::new(&ws_b);
    assert!(std::fs::read_to_string(pb.join(".ocadox/lessons.md")).unwrap().contains("Use tabs in Makefiles"));
    assert!(pb.join(".ocadox/commands/ship.md").exists());
    assert!(std::fs::read_to_string(pb.join(".ocadox/design.md")).unwrap().contains("#ff9db5"));
    assert!(pb.join(".ocadox/design/ref.png").exists());
    assert!(std::fs::read_to_string(pb.join(".ocadox/scores.json")).unwrap().contains("91"));
    // Importing again changes nothing.
    let again = b.call("packImport", vec![json!(file), json!({})]).await.unwrap();
    assert_eq!(again["models_added"].as_array().unwrap().len(), 0);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compare_runs_agents_against_hidden_checks() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    let task = ocadox_core::compare::Task {
        name: "greet".into(),
        task: "Write hi into out.txt".into(),
        check: "grep -q hi out.txt && test -f hidden.txt".into(),
        files: vec![("README.md".into(), "start\n".into())],
        hidden: vec![("hidden.txt".into(), "x".into())],
    };
    let agents = vec![
        ocadox_core::compare::agent("doer", Some("echo hi > out.txt # {task}")).unwrap(),
        ocadox_core::compare::agent("idle", Some("true")).unwrap(),
    ];
    assert!(ocadox_core::compare::agent("nobody-knows-me", None).is_err());
    let r = ocadox_core::compare::compare(&e, &agents, &[task], 1, |_| {}).await.unwrap();
    assert_eq!(r["totals"]["doer"]["passed"], 1, "{r}");
    assert_eq!(r["totals"]["idle"]["passed"], 0);
    assert!(ocadox_core::compare::markdown(&r).contains("| greet | pass"));
    let latest = e.call("compareLatest", vec![]).await.unwrap();
    assert_eq!(latest["report"]["agents"], json!(["doer", "idle"]));
    assert_eq!(ocadox_core::compare::builtin().len(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hunks_can_be_accepted_one_at_a_time() {
    let ws = tmp_repo();
    let lines: String = (1..=40).map(|i| format!("line {i}\n")).collect();
    std::fs::write(std::path::Path::new(&ws).join("notes.txt"), &lines).unwrap();
    for c in [vec!["add", "-A"], vec!["commit", "-qm", "notes"]] {
        std::process::Command::new("git").args(&c).current_dir(&ws).output().unwrap();
    }
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}})), true);
    e.start();
    let run = e.start_run_opts("add a greeting module", Default::default()).unwrap();
    wait_done(&run).await;
    // Two separate edits in the run's copy, far apart so they're two hunks.
    let p = std::path::Path::new(&run.sandbox.root()).join("notes.txt");
    let changed = lines.replace("line 2\n", "line two\n").replace("line 38\n", "line thirty-eight\n");
    std::fs::write(&p, changed).unwrap();
    let files = e.call("hunks", vec![json!(run.id)]).await.unwrap();
    let notes = files.as_array().unwrap().iter().find(|f| f["path"] == "notes.txt").unwrap().clone();
    assert_eq!(notes["hunks"].as_array().unwrap().len(), 2);
    let r = e.call("acceptHunks", vec![json!(run.id), json!([["notes.txt", 1]])]).await.unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let now = std::fs::read_to_string(std::path::Path::new(&ws).join("notes.txt")).unwrap();
    assert!(now.contains("line thirty-eight") && now.contains("line 2\n"));
    assert_ne!(run.state(), "merged", "the run stays open");
    let r = e.call("acceptHunks", vec![json!(run.id), json!([["notes.txt", 0]])]).await.unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let now = std::fs::read_to_string(std::path::Path::new(&ws).join("notes.txt")).unwrap();
    assert!(now.contains("line two") && now.contains("line thirty-eight"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pasted_images_reach_the_run() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}})), true);
    e.start();
    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let opts = ocadox_core::engine::RunOpts::from_json(&json!({"images": [{"name": "Screen Shot.PNG", "data": png}]}));
    let run = e.start_run_opts("make it look like this", opts).unwrap();
    assert!(run.task.contains(".ocadox/attachments/image-1.png"), "{}", run.task);
    wait_done(&run).await;
    assert!(std::path::Path::new(&run.sandbox.root()).join(".ocadox/attachments/image-1.png").is_file());
    let files = e.call("hunks", vec![json!(run.id)]).await.unwrap();
    let paths: Vec<String> = files.as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap().to_string()).collect();
    assert!(paths.iter().all(|p| !p.starts_with(".ocadox/")), "attachments stay out of the changes: {paths:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merged_changes_get_a_written_commit() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}})), true);
    e.start();
    let run = e.start_run_opts("add a greeting module", Default::default()).unwrap();
    wait_done(&run).await;
    assert!(e.call("commit", vec![json!("x")]).await.is_err(), "nothing staged yet");
    e.call("merge", vec![json!(run.id)]).await.unwrap();
    let m = e.call("commitMessage", vec![json!(run.id)]).await.unwrap();
    assert_eq!(m["subject"], "Add a greeting module", "{m}");
    let c = e.call("commit", vec![m["subject"].clone(), m["body"].clone()]).await.unwrap();
    assert!(!c["commit"].as_str().unwrap().is_empty());
    let log = std::process::Command::new("git").args(["log", "-1", "--format=%s%n%b"]).current_dir(&ws).output().unwrap();
    let log = String::from_utf8_lossy(&log.stdout);
    assert!(log.starts_with("Add a greeting module") && log.contains("changelog"), "{log}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_streams_takes_input_and_stops() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    let mut rx = e.bus.subscribe();
    let r = e.call("termStart", vec![json!("printf '\\033[32mok\\033[0m\\n'; read name; echo hi $name; sleep 30"), json!("")]).await.unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    e.call("termInput", vec![json!(id), json!("Ada")]).await.unwrap();
    let mut text = String::new();
    let mut exit = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline && exit.is_none() {
        if let Ok(Ok(ev)) = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await {
            if ev["type"] == "term" && ev["id"] == id.as_str() {
                text += ev["data"].as_str().unwrap_or("");
                if ev.get("exit").is_some() {
                    exit = Some(ev["exit"].clone());
                }
            }
        }
        if text.contains("hi Ada") && exit.is_none() {
            e.call("termStop", vec![json!(id)]).await.unwrap();
        }
    }
    assert!(text.contains("\u{1b}[32mok"), "colours kept: {text:?}");
    assert!(text.contains("hi Ada"));
    assert_eq!(exit, Some(Value::Null), "stopped, so no exit code");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leaderboard_uses_practice_tasks_when_there_is_no_history() {
    if ocadox_core::proc::which(ocadox_core::compare::py()).is_none() {
        return;
    }
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    assert!(ocadox_core::bench::mine(&e, "code", &["coder-24b".into()], 1, |_, _, _| {}).await.is_err(), "your own tasks only: none yet");
    let r = ocadox_core::bench::mine_from(&e, "code", &["coder-24b".into()], 1, ocadox_core::bench::Source::Auto, |_, _, _| {}).await.unwrap();
    assert_eq!(r["suite"], "practice");
    assert_eq!(r["tasks"], 1);
    let row = &r["models"][0];
    assert_eq!(row["model"], "coder-24b");
    assert_eq!(row["results"][0]["task"], "write-function");
    assert!(row["results"][0]["score"].is_number());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_mode_works_alone_checks_itself_and_asks_helpers() {
    let ws = tmp_repo();
    // A check that fails until a file exists, so the agent gets sent back once.
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "ask", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": ["test -f ocadox-demo/ok"], "max_retries": 1}})), true);
    e.start();
    let mut rx = e.bus.subscribe();
    let run = e.start_run_opts("add a greeting module", ocadox_core::engine::RunOpts { style: Some("agent".into()), attempts: Some(1), ..Default::default() }).unwrap();
    assert_eq!(run.style, "agent");
    // Make the check pass partway through, as if the agent had fixed it.
    let mut sent_back = false;
    let mut saw_plan_steps = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while run.active() && std::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            if ev["type"] == "note" && ev["text"].as_str().unwrap_or("").contains("sending it back") {
                sent_back = true;
                let root = run.sandbox.root();
                let _ = std::fs::create_dir_all(std::path::Path::new(&root).join("ocadox-demo"));
                std::fs::write(std::path::Path::new(&root).join("ocadox-demo/ok"), "").unwrap();
            }
            if ev["type"] == "plan" && saw_plan_steps == 0 {
                saw_plan_steps = ev["steps"].as_array().map(|a| a.len()).unwrap_or(0);
            }
        }
    }
    assert!(sent_back, "a failing check sends the agent back before it may finish");
    assert_eq!(saw_plan_steps, 1, "no plan: one agent step to start");
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());

    // The ask tool reaches another model and comes back with its answer.
    let mut args = serde_json::Map::new();
    args.insert("ocadox".into(), json!("reason"));
    args.insert("question".into(), json!("why does it fail?"));
    let caller = run.board.lock().unwrap().steps[0].model.clone().unwrap();
    // Passing the checks goes into the model's record, not only failing them.
    assert_eq!(e.history.get(&caller, "code"), (1, 0), "one verified step, passed");
    let (ok, answer) = ocadox_core::tools::call(&e, &run, &[], "ask", &args, Some(&caller)).await;
    assert!(ok && answer.contains("says:") && answer.contains("upper-cased"), "{answer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_uses_the_projects_own_tests_when_none_are_set() {
    let ws = tmp_repo();
    std::fs::write(std::path::Path::new(&ws).join("Makefile"), "test:\n\ttrue\n").unwrap();
    let e = Engine::new(demo_cfg(&ws, json!({"look": {"enabled": false}, "checker": {"commands": [], "detect": true}})), true);
    e.start();
    let run = e.start_run_opts("add a greeting module", Default::default()).unwrap();
    assert_eq!(run.checks.as_deref(), Some(&["make test".to_string()][..]));
    assert_eq!(run.attempts, 2, "with checks, a second attempt is ready if the first fails");
    wait_done(&run).await;

    // Turned off, or nothing to find: no checks, and one attempt.
    let e = Engine::new(demo_cfg(&ws, json!({"look": {"enabled": false}, "checker": {"commands": [], "detect": false}})), true);
    e.start();
    let run = e.start_run_opts("add a greeting module", Default::default()).unwrap();
    assert!(run.checks.is_none());
    assert_eq!(run.attempts, 1);
    wait_done(&run).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_results_correct_the_estimates_fairly() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"routing": "learned"})), true);
    // coder-24b is estimated at 86 for code but passed only 3 of 10 checks.
    for i in 0..10 {
        e.history.record("coder-24b", "code", i < 3);
    }
    let st = e.state();
    let score = |id: &str| st["models"].as_array().unwrap().iter().find(|m| m["id"] == id).unwrap()["scores"]["code"].clone();
    let (coder, reasoner) = (score("coder-24b"), score("reasoner-14b"));
    assert_eq!(coder["results"], 10);
    assert_eq!(reasoner["results"], 0);
    // Its real results pull it down...
    assert!(coder["score"].as_f64().unwrap() < 40.0, "{coder}");
    // ...and the unmeasured model's estimate (64) is scaled by the same
    // reality check, so the measured model isn't punished for being measured.
    let r = reasoner["score"].as_f64().unwrap();
    assert!(r < 30.0 && r < coder["score"].as_f64().unwrap(), "{reasoner} vs {coder}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn models_that_cant_make_tool_calls_lose_to_ones_that_can() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"routing": "learned", "require_tools": false})), true);
    e.refresh_availability().await;
    assert_eq!(e.router.ranked("code")[0].0, "coder-24b");
    let state = e.cfg.read().unwrap().state_dir();
    std::fs::write(state.join("doctor.json"), json!({"models": [{"model": "coder-24b", "tool_calls": "broken", "native_tools": "unreliable"}]}).to_string()).unwrap();
    assert_eq!(e.router.ranked("code")[0].0, "reasoner-14b");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_models_that_can_make_tool_calls_get_work() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    let state = e.cfg.read().unwrap().state_dir();
    std::fs::write(state.join("doctor.json"), json!({"models": [
        {"model": "coder-24b", "tool_calls": "broken", "native_tools": "unreliable"},
        {"model": "reasoner-14b", "tool_calls": "clean", "native_tools": "works"}
    ]}).to_string()).unwrap();
    let st = e.refresh_availability().await;
    assert_eq!(st["coder-24b"], "no_tools");
    assert_eq!(st["reasoner-14b"], "ready");
    assert!(e.router.ranked("code").iter().all(|(m, _)| m != "coder-24b"));

    // Turned off, every working model is used again.
    e.cfg.write().unwrap().require_tools = false;
    assert_eq!(e.refresh_availability().await["coder-24b"], "ready");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_limited_to_a_folder_only_changes_that_folder() {
    let ws = tmp_repo();
    let w = std::path::Path::new(&ws);
    std::fs::create_dir_all(w.join("app")).unwrap();
    std::fs::create_dir_all(w.join("lib")).unwrap();
    std::fs::write(w.join("app/main.txt"), "app\n").unwrap();
    std::fs::write(w.join("lib/keep.txt"), "lib\n").unwrap();
    assert!(Command::new("git").args(["add", "."]).current_dir(w).status().unwrap().success());
    assert!(Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "folders"]).current_dir(w).status().unwrap().success());
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": [], "detect": false}})), true);
    e.start();

    // A folder that isn't there is caught before anything runs.
    let err = e.start_run_opts("x", ocadox_core::engine::RunOpts { scope: Some(vec!["nope".into()]), ..Default::default() }).err().expect("a missing folder is an error");
    assert!(err.to_string().contains("no folder called nope"), "{err}");

    let run = e.start_run_opts("add a greeting module", ocadox_core::engine::RunOpts { scope: Some(vec!["./app/".into()]), ..Default::default() }).unwrap();
    assert_eq!(run.scope, vec!["app"]);
    wait_done(&run).await;
    let root = run.sandbox.root();
    let r = std::path::Path::new(&root);
    let call = |tool: &str, args: Value| {
        let (e, run) = (&e, &run);
        let tool = tool.to_string();
        async move { ocadox_core::tools::call(e, run, &[], &tool, args.as_object().unwrap(), None).await }
    };

    // Writing outside the folder is refused; inside is fine.
    let (ok, msg) = call("write", json!({"path": "lib/new.txt", "content": "x"})).await;
    assert!(!ok && msg.contains("outside this task's folder"), "{msg}");
    assert!(!r.join("lib/new.txt").exists());
    let (ok, _) = call("write", json!({"path": "app/new.txt", "content": "x"})).await;
    assert!(ok);
    let (ok, msg) = call("edit", json!({"path": "lib/keep.txt", "oldString": "lib", "newString": "changed"})).await;
    assert!(!ok, "{msg}");

    // A command's changes outside are undone; inside they stay. It starts in the folder.
    let (ok, msg) = call("shell", json!({"command": "echo made > here.txt && echo x > ../lib/stray.txt && echo more >> ../README.md"})).await;
    assert!(ok, "{msg}");
    assert!(msg.contains("Undone"), "{msg}");
    assert!(r.join("app/here.txt").exists(), "the command ran in app/");
    assert!(!r.join("lib/stray.txt").exists());
    assert_eq!(std::fs::read_to_string(r.join("README.md")).unwrap(), "hi\n");

    // A follow-up stays in the same folder.
    let next = e.follow_up(&run, "now add a goodbye too").await.unwrap();
    assert_eq!(next.scope, vec!["app"]);
    wait_done(&next).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quiet_run_never_asks_and_reports_only_the_result() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "ask", "worktrees": true}, "look": {"enabled": false}})), true);
    e.start();
    let mut rx = e.bus.subscribe();
    let run = e.start_run_opts("add a greeting module", ocadox_core::engine::RunOpts { quiet: Some(true), review: true, ..Default::default() }).unwrap();
    assert!(run.quiet && !run.review, "quiet runs don't stop for a plan review");
    let mut summary = None;
    while summary.is_none() {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(120), rx.recv()).await.expect("the run finishes").unwrap();
        assert_ne!(ev["type"], "approval", "a quiet run never asks");
        if ev["type"] == "quiet-done" && ev["runId"] == run.id.as_str() {
            summary = Some(ev);
        }
    }
    let summary = summary.unwrap();
    // Sent after the final state, so it says how the run really ended.
    assert_eq!(summary["state"], run.state().as_str());
    assert_eq!(summary["state"], "done");
    assert!(summary["files"].as_u64().unwrap() > 0);

    // A command that needs approval is skipped, not asked about, and listed.
    let (ok, msg) = ocadox_core::tools::call(&e, &run, &[], "shell", json!({"command": "touch made-by-agent.txt"}).as_object().unwrap(), None).await;
    assert!(!std::path::Path::new(&run.sandbox.root()).join("made-by-agent.txt").exists(), "{ok} {msg}");
    assert_eq!(run.sandbox.refused.lock().unwrap().clone(), vec!["touch made-by-agent.txt".to_string()]);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_make_images_and_videos_and_look_at_them() {
    use std::os::unix::fs::PermissionsExt;
    let ws = tmp_repo();
    std::fs::create_dir_all(std::path::Path::new(&ws).join("art")).unwrap();
    std::fs::write(std::path::Path::new(&ws).join("art/.keep"), "").unwrap();
    // A stand-in for sd-cli: records its arguments, writes the output file.
    let media = std::env::temp_dir().join(format!("ocadox-media-{:08x}", rand::random::<u32>()));
    std::fs::create_dir_all(media.join("bin")).unwrap();
    std::fs::create_dir_all(media.join("models")).unwrap();
    let log = media.join("args.txt");
    let script = format!("#!/bin/sh\necho \"$@\" >> {}\nwhile [ $# -gt 0 ]; do if [ \"$1\" = -o ]; then printf made > \"$2\"; fi; shift; done\n", log.display());
    std::fs::write(media.join("bin/sd-cli"), script).unwrap();
    std::fs::set_permissions(media.join("bin/sd-cli"), std::fs::Permissions::from_mode(0o755)).unwrap();
    for id in ["fast-image", "fast-video"] {
        for f in ocadox_core::media::preset(id).unwrap().files {
            std::fs::write(media.join("models").join(f.name()), "x").unwrap();
        }
    }
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "media": {"dir": media}})), true);
    e.start();
    assert!(ocadox_core::media::ready(&e, "image") && ocadox_core::media::ready(&e, "video"));
    let run = e.start_run_opts("add a greeting module", ocadox_core::engine::RunOpts { scope: Some(vec!["art".into()]), ..Default::default() }).unwrap();
    wait_done(&run).await;
    let root = run.sandbox.root();
    let call = |tool: &'static str, args: Value| {
        let (e, run) = (&e, &run);
        async move { ocadox_core::tools::call(e, run, &[], tool, args.as_object().unwrap(), Some("coder-24b")).await }
    };

    let (ok, msg) = call("make_image", json!({"prompt": "a gold coin sprite", "path": "art/coin.png", "width": 500, "height": 500})).await;
    assert!(ok, "{msg}");
    assert_eq!(std::fs::read_to_string(std::path::Path::new(&root).join("art/coin.png")).unwrap(), "made");
    let args = std::fs::read_to_string(&log).unwrap();
    assert!(args.contains("--steps 4") && args.contains("-W 496") && args.contains("a gold coin sprite"), "{args}");

    // Outside the task's folder: refused.
    let (ok, msg) = call("make_image", json!({"prompt": "x", "path": "coin.png"})).await;
    assert!(!ok && msg.contains("outside this task's folder"), "{msg}");
    // Quality isn't set up: the fast one does it.
    let (ok, msg) = call("make_image", json!({"prompt": "poster", "path": "art/poster.png", "quality": "quality"})).await;
    assert!(ok && msg.contains("Fast images"), "{msg}");

    let (ok, msg) = call("make_video", json!({"prompt": "waves", "path": "art/intro.mp4"})).await;
    assert!(!ok && msg.contains(".webm"), "{msg}");
    let (ok, msg) = call("make_video", json!({"prompt": "waves", "path": "art/intro.webm", "seconds": 2})).await;
    assert!(ok, "{msg}");
    assert!(std::fs::read_to_string(&log).unwrap().contains("--video-frames 33"));

    let (ok, msg) = call("see", json!({"path": "art/coin.png", "question": "What is it?"})).await;
    assert!(ok && msg.contains("gold coin"), "{msg}");
    let _ = std::fs::remove_dir_all(media);
}

/// A stand-in with the same shape as Kenneth York's Art: a PHP file whose
/// painting page has render(), usePhoto(), STYLES, PHOTO and playProcess().
const FAKE_ART_APP: &str = r#"<?php
function serve_app(bool $live = false): void { ?>
<!DOCTYPE html><html><body>
<canvas id="art" width="300" height="300"></canvas><input id="seed">
<select id="vfmt"><option value="vt">vt</option><option value="sq">sq</option></select>
<select id="vlen"><option value="custom">custom</option></select><input id="vcustom"><select id="vsnd"><option value="none">none</option></select>
<script>window.SEEDWORKS={csrf:<?= json_encode($_SESSION['csrf']) ?>};
const STYLES=['any','landscape','seaside'],PHOTO={oil:1,mine:1},cv=document.getElementById('art'),g=cv.getContext('2d');let style='any',photo=null;
function usePhoto(img){photo=img}
function render(seed,st,record=true){g.fillStyle='hsl('+(seed%360)+',60%,50%)';g.fillRect(0,0,300,300);if(st.startsWith('ph_')&&photo)g.drawImage(photo,50,50,200,200);window.lastPainted=st}
async function playProcess(record){const secs=+document.getElementById('vcustom').value;const rec=new MediaRecorder(cv.captureStream(15));rec.start(500);
  const t0=performance.now();await new Promise(r=>{(function f(){g.fillStyle='hsl('+((performance.now()-t0)/10%360)+',70%,50%)';g.fillRect(0,0,300,300);if(performance.now()-t0<secs*1000)requestAnimationFrame(f);else r()})()});
  await new Promise(r=>{rec.onstop=r;rec.stop()})}
</script></body></html>
<?php }
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_paint_with_your_own_art_engine() {
    let ws = tmp_repo();
    let app = std::path::Path::new(&ws).join("art-app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("index.php"), FAKE_ART_APP).unwrap();
    let media = std::env::temp_dir().join(format!("ocadox-art-{:08x}", rand::random::<u32>()));
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "media": {"dir": media}, "art": {"app": app}})), true);
    if !ocadox_core::art::available(&e) {
        eprintln!("No Chrome here: skipping the painting test.");
        return;
    }
    e.start();
    let run = e.start_run_opts("add a greeting module", Default::default()).unwrap();
    wait_done(&run).await;
    let root = std::path::PathBuf::from(run.sandbox.root());
    std::fs::write(root.join("shot.png"), base64::Engine::decode(&base64::engine::general_purpose::STANDARD, "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==").unwrap()).unwrap();
    let call = |tool: &'static str, args: Value| {
        let (e, run) = (&e, &run);
        async move { ocadox_core::tools::call(e, run, &[], tool, args.as_object().unwrap(), None).await }
    };

    let (ok, msg) = call("paint", json!({"style": "landscape", "seed": 314, "path": "art/key.png"})).await;
    assert!(ok, "{msg}");
    let png = std::fs::read(root.join("art/key.png")).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    assert!(msg.contains("seed 314") && msg.contains("no AI"), "{msg}");

    // Paint my photo: a project image repainted in a photo style.
    let (ok, msg) = call("paint", json!({"style": "oil", "photo": "shot.png", "path": "art/shot-oil.png"})).await;
    assert!(ok && msg.contains(" oil "), "{msg}");

    let (ok, msg) = call("paint", json!({"style": "cubism-ish", "path": "art/x.png"})).await;
    assert!(!ok && msg.contains("landscape") && msg.contains("mine"), "the styles are listed: {msg}");

    // A promo: the painting with a headline and button, at YouTube thumbnail size.
    let (ok, msg) = call("promo", json!({"kind": "thumbnail", "title": "Block Worlds is out", "cta": "Play free", "style": "landscape", "path": "art/thumb.png"})).await;
    assert!(ok, "{msg}");
    let png = std::fs::read(root.join("art/thumb.png")).unwrap();
    let dim = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    assert_eq!((dim(16), dim(20)), (1280, 720));
    let (ok, msg) = call("promo", json!({"kind": "billboard", "title": "x", "path": "art/x.png"})).await;
    assert!(!ok && msg.contains("thumbnail, square"), "{msg}");

    let (ok, msg) = call("paint_video", json!({"style": "seaside", "seconds": 5, "shape": "sq", "path": "art/process.mp4"})).await;
    assert!(ok, "{msg}");
    let made = ["art/process.mp4", "art/process.webm"].iter().map(|p| root.join(p)).find(|p| p.is_file()).expect("a video file");
    assert!(std::fs::metadata(made).unwrap().len() > 1000);
    let _ = std::fs::remove_dir_all(media);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_in_a_copy_then_bring_it_back() {
    let ws = tmp_repo();
    let w = std::path::Path::new(&ws);
    std::fs::write(w.join(".gitignore"), "assets/\n").unwrap();
    std::fs::create_dir_all(w.join("assets")).unwrap();
    std::fs::write(w.join("assets/song.ogg"), "big").unwrap();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    let made = ocadox_core::copy::make(&e).await.unwrap();
    let copy = std::path::PathBuf::from(made["copy"].as_str().unwrap());
    assert!(copy.join("assets/song.ogg").is_file(), "the copy has files git doesn't track, so it runs");
    assert!(!copy.join(".ocadox/worktrees").exists());
    assert_eq!(ocadox_core::copy::make(&e).await.unwrap()["copy"], made["copy"], "asking again returns the same copy");

    // A change in the copy (not committed) comes back into the main repository.
    std::fs::write(copy.join("README.md"), "hi from the copy\n").unwrap();
    let back = ocadox_core::copy::back(&e).await.unwrap();
    assert_eq!(back["commits"], 1);
    assert_eq!(std::fs::read_to_string(w.join("README.md")).unwrap(), "hi from the copy\n");

    // The same line changed in both places: nothing changes, and it says why.
    std::fs::write(copy.join("README.md"), "copy says\n").unwrap();
    std::fs::write(w.join("README.md"), "main says\n").unwrap();
    assert!(Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qam", "main edit"]).current_dir(w).status().unwrap().success());
    let err = ocadox_core::copy::back(&e).await.unwrap_err().to_string();
    assert!(err.contains("README.md") && err.contains("changed in both"), "{err}");
    assert_eq!(std::fs::read_to_string(w.join("README.md")).unwrap(), "main says\n");
    assert!(!w.join(".git/MERGE_HEAD").exists());
    let _ = std::fs::remove_dir_all(copy);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writing_tasks_go_to_the_writer_and_skip_the_tests() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "default_style": "agent"})), true);
    e.start();
    let mut rx = e.bus.subscribe();
    let run = e.start_run_opts("Write lore for the five factions in docs/lore.md", Default::default()).unwrap();
    let mut route = None;
    while route.is_none() {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(60), rx.recv()).await.unwrap().unwrap();
        if ev["type"] == "route" && ev["runId"] == run.id.as_str() && ev["stepId"] == "s1" {
            route = Some(ev);
        }
    }
    assert_eq!(route.unwrap()["kind"], "write");
    wait_done(&run).await;
    assert_eq!(run.board.lock().unwrap().steps[0].kind, "write");
}

#[test]
fn read_only_commands_need_no_approval() {
    use ocadox_core::sandbox::read_only;
    for ok in ["git status", "git diff --stat", "git log -5", "ls -la src", "cat README.md", "grep -rn login src", "find . -name '*.py'"] {
        assert!(read_only(ok), "{ok}");
    }
    for no in ["rm -rf x", "git push", "git commit -m x", "find . -delete", "find . -exec rm {} ;", "python app.py", "git branch -D main"] {
        assert!(!read_only(no), "{no}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_agents_run_tasks_and_help_others() {
    let ws = tmp_repo();
    // An OpenCode-style agent file in the project.
    let dir = std::path::Path::new(&ws).join(".opencode/agent");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("docs.md"), "---\ndescription: Writes docs\nmode: primary\nmodel: reason\ntools:\n  bash: false\n---\nYou write documentation only.\n").unwrap();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}})), true);
    e.start();
    let names: Vec<String> = e.call("agents", vec![]).await.unwrap().as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, vec!["docs", "explore", "review"]);

    let run = e.start_run_opts("@docs add a greeting module", Default::default()).unwrap();
    assert_eq!(run.agent.as_deref(), Some("docs"));
    assert_eq!(run.task, "add a greeting module", "the @mention is taken off the task");
    assert_eq!(run.style, "agent");
    wait_done(&run).await;
    let reasoner = e.router.route("reason").unwrap().model;
    assert_eq!(run.board.lock().unwrap().steps[0].model.as_deref(), Some(reasoner.as_str()), "runs on the model the file names");

    // A custom subagent, called by name.
    let mut args = serde_json::Map::new();
    args.insert("agent".into(), json!("explore"));
    args.insert("prompt".into(), json!("where is the greeting?"));
    let (ok, answer) = ocadox_core::tools::call(&e, &run, &[], "subagent", &args, None).await;
    assert!(ok && answer.starts_with("explore"), "{answer}");
    args.insert("agent".into(), json!("nobody"));
    let (ok, err) = ocadox_core::tools::call(&e, &run, &[], "subagent", &args, None).await;
    assert!(!ok && err.contains("explore") && err.contains("review"), "{err}");

    // Saving one from the app.
    let saved = e.call("saveAgent", vec![json!("Tester"), json!("Writes tests"), json!("subagent"), json!("fast"), json!(["shell"]), json!("You write tests.")]).await.unwrap();
    assert!(saved["path"].as_str().unwrap().ends_with("tester.md"));
    let t = ocadox_core::agents::get(&e, "tester").unwrap();
    assert!(!t.allows("shell") && t.allows("write") && t.subagent() && !t.primary());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn best_of_n_tries_the_whole_task_and_stops_at_a_pass() {
    let ws = tmp_repo();
    // A check that passes, so the first attempt wins and the rest aren't needed.
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": ["true"]}})), true);
    e.start();
    let mut rx = e.bus.subscribe();
    let run = e.start_run_opts("add a greeting module", ocadox_core::engine::RunOpts { style: Some("agent".into()), attempts: Some(4), ..Default::default() }).unwrap();
    assert_eq!(run.attempts, 4);
    let mut start = Value::Null;
    let mut entries = 0;
    let mut skipped = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    while (run.active() || run.receipt.lock().unwrap().is_none()) && std::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            if ev["type"] == "tournament" && ev["state"] == "start" {
                start = ev.clone();
            }
            if ev["type"] == "tournament" && ev["state"] == "entry" {
                entries += 1;
            }
            if ev["type"] == "note" && ev["text"].as_str().unwrap_or("").contains("weren't needed") {
                skipped = true;
            }
        }
    }
    assert_eq!(start["best_of"], true, "{start}");
    assert_eq!(start["models"].as_array().unwrap().len(), 4, "more attempts than coding models: they repeat");
    assert_eq!(entries, 1, "stopped at the first pass");
    assert!(skipped);
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
    let summary = run.board.lock().unwrap().steps[0].summary.clone().unwrap_or_default();
    assert!(summary.contains("best of 1 attempts") || summary.contains("best of"), "{summary}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skills_are_listed_loaded_and_saved() {
    let ws = tmp_repo();
    let d = std::path::Path::new(&ws).join(".claude/skills/releases");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("SKILL.md"), "---\nname: releases\ndescription: Use when making a release\n---\nBump the version, then tag.\nSee checklist.md.").unwrap();
    std::fs::write(d.join("checklist.md"), "- [ ] changelog").unwrap();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}})), true);
    e.start();
    let names: Vec<String> = e.call("skills", vec![]).await.unwrap().as_array().unwrap().iter().map(|k| k["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names[0], "releases", "project skills first: {names:?}");
    assert!(names.contains(&"debugging".to_string()));
    let run = e.start_run_opts("add a greeting module", Default::default()).unwrap();
    wait_done(&run).await;
    let mut a = serde_json::Map::new();
    a.insert("name".into(), json!("releases"));
    let (ok, body) = ocadox_core::tools::call(&e, &run, &[], "skill", &a, None).await;
    assert!(ok && body.contains("Bump the version") && body.contains("checklist.md"), "{body}");
    a.insert("file".into(), json!("checklist.md"));
    let (ok, f) = ocadox_core::tools::call(&e, &run, &[], "skill", &a, None).await;
    assert!(ok && f.contains("changelog"));
    a.insert("file".into(), json!("../../../etc/passwd"));
    assert!(!ocadox_core::tools::call(&e, &run, &[], "skill", &a, None).await.0, "stays inside the skill's folder");
    // Agents see the menu.
    assert!(ocadox_core::skills::menu(&e).contains("- releases: Use when making a release"));
    e.call("saveSkill", vec![json!("Deploys"), json!("Use when deploying"), json!("Run make deploy.")]).await.unwrap();
    assert!(ocadox_core::skills::get(&e, "deploys").is_some());
}

/// A stand-in for ACE-Step's API: health, take a job, finish it, serve the file.
#[cfg(unix)]
async fn fake_ace_step() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut c, _)) = l.accept().await else { return };
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read the headers, then the body by its length.
                let (head, mut body) = loop {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break (String::from_utf8_lossy(&buf[..i]).to_string(), buf[i + 4..].to_vec());
                    }
                };
                let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                while body.len() < len {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
                let line = head.lines().next().unwrap_or("").to_string();
                log.lock().unwrap().push(format!("{line} {}", String::from_utf8_lossy(&body)));
                let (ctype, out): (&str, Vec<u8>) = if line.contains("/health") {
                    ("application/json", br#"{"data":{"status":"ok"},"code":200}"#.to_vec())
                } else if line.contains("/release_task") {
                    ("application/json", br#"{"data":{"task_id":"t1","status":"queued"},"code":200}"#.to_vec())
                } else if line.contains("/query_result") {
                    ("application/json", br#"{"data":[{"task_id":"t1","status":1,"result":"[{\"file\": \"/v1/audio?path=%2Ftmp%2Fsong.mp3\", \"status\": 1}]"}],"code":200}"#.to_vec())
                } else if line.contains("/v1/audio") {
                    ("audio/mpeg", b"ID3song".to_vec())
                } else {
                    ("text/plain", b"no".to_vec())
                };
                let resp = format!("HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", out.len());
                let _ = c.write_all(resp.as_bytes()).await;
                let _ = c.write_all(&out).await;
            });
        }
    });
    (url, seen)
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_make_voices_music_and_sounds_routed_by_the_brain() {
    use std::os::unix::fs::PermissionsExt;
    let ws = tmp_repo();
    std::fs::create_dir_all(std::path::Path::new(&ws).join("audio")).unwrap();
    std::fs::write(std::path::Path::new(&ws).join("audio/.keep"), "").unwrap();
    let media = std::env::temp_dir().join(format!("ocadox-audio-{:08x}", rand::random::<u32>()));
    std::fs::create_dir_all(&media).unwrap();
    // A stand-in for the voice model's Python: notes what it was asked and writes a WAV.
    let py = media.join("python");
    let asked = media.join("asked.json");
    std::fs::write(&py, format!("#!/bin/sh\ncp \"$2\" {}\npython3 -c 'import json,sys; a=json.load(open(sys.argv[1])); open(a[\"out\"],\"wb\").write(b\"RIFFvoice\")' \"$2\"\n", asked.display())).unwrap();
    std::fs::set_permissions(&py, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (ace, seen) = fake_ace_step().await;
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "media": {"dir": media}, "audio": {"python": py, "music_url": ace}})), true);
    e.start();
    let mut rx = e.bus.subscribe();
    let run = e.start_run_opts("add a greeting module", ocadox_core::engine::RunOpts { scope: Some(vec!["audio".into()]), ..Default::default() }).unwrap();
    wait_done(&run).await;
    let root = std::path::PathBuf::from(run.sandbox.root());
    let call = |tool: &'static str, args: Value| {
        let (e, run) = (&e, &run);
        async move { ocadox_core::tools::call(e, run, &[], tool, args.as_object().unwrap(), Some("coder-24b")).await }
    };

    // A sound effect: a real WAV, the same each time for a seed.
    let (ok, msg) = call("make_sound", json!({"kind": "coin", "path": "audio/coin.wav", "seed": 5})).await;
    assert!(ok, "{msg}");
    let wav = std::fs::read(root.join("audio/coin.wav")).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(wav, ocadox_core::sfx::make("coin", 5).unwrap().0);
    let (ok, msg) = call("make_sound", json!({"kind": "coin", "path": "coin.wav"})).await;
    assert!(!ok && msg.contains("outside this task's folder"), "{msg}");

    // A voice described in words: the brain picks the voice-design engine.
    let (ok, msg) = call("speak", json!({"text": "Mind the dark.", "voice": "gruff old dwarf", "path": "audio/dwarf.wav"})).await;
    assert!(ok, "{msg}");
    assert_eq!(std::fs::read(root.join("audio/dwarf.wav")).unwrap(), b"RIFFvoice");
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&asked).unwrap()).unwrap();
    assert_eq!((a["mode"].as_str(), a["voice"].as_str(), a["language"].as_str()), (Some("design"), Some("gruff old dwarf"), Some("English")));
    // With a clip to sound like: cloning.
    std::fs::write(root.join("audio/me.wav"), "clip").unwrap();
    let (ok, msg) = call("speak", json!({"text": "Hello.", "like": "audio/me.wav", "path": "audio/hello.wav"})).await;
    assert!(ok, "{msg}");
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&asked).unwrap()).unwrap();
    assert_eq!(a["mode"], "clone");
    assert_eq!(e.history.get("qwen3-tts-clone", "voice"), (1, 0));

    // Music from the ACE-Step server, an instrumental when there are no lyrics.
    let (ok, msg) = call("make_music", json!({"prompt": "calm village theme, harp", "path": "audio/village.mp3", "seconds": 30})).await;
    assert!(ok, "{msg}");
    assert_eq!(std::fs::read(root.join("audio/village.mp3")).unwrap(), b"ID3song");
    let reqs = seen.lock().unwrap().join("\n");
    assert!(reqs.contains("[Instrumental]") && reqs.contains("\"audio_duration\":30") && reqs.contains("path=%2Ftmp%2Fsong.mp3"), "{reqs}");

    // Each pick was announced with its reason.
    let mut picks = vec![];
    while let Ok(ev) = rx.try_recv() {
        if ev["type"] == "route" && ["voice", "music", "sound"].contains(&ev["kind"].as_str().unwrap_or("")) {
            picks.push(ev["model"].as_str().unwrap_or("").to_string());
        }
    }
    assert!(picks.starts_with(&["synth".into(), "qwen3-tts-design".into(), "qwen3-tts-clone".into(), "ace-step".into()]), "{picks:?}");

    // Music on a video.
    if ocadox_core::audio::ffmpeg_ready() {
        let v = root.join("audio/clip.mp4");
        let made = std::process::Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=blue:s=64x64:d=1", "-c:v", "libx264", "-pix_fmt", "yuv420p"]).arg(&v).status().unwrap();
        assert!(made.success());
        let (ok, msg) = call("mix_audio", json!({"video": "audio/clip.mp4", "audio": "audio/coin.wav", "path": "audio/clip-sound.mp4"})).await;
        assert!(ok, "{msg}");
        let probe = std::process::Command::new("ffprobe").args(["-v", "error", "-show_entries", "stream=codec_type", "-of", "csv=p=0"]).arg(root.join("audio/clip-sound.mp4")).output().unwrap();
        let kinds = String::from_utf8_lossy(&probe.stdout).to_string();
        assert!(kinds.contains("video") && kinds.contains("audio"), "{kinds}");
    }
    let _ = std::fs::remove_dir_all(media);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn models_kept_loaded_stay_loaded_and_win_close_routes() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    // The plan starts with the best coder and fits in the GPU.
    let p = ocadox_core::keep::plan(&e);
    assert_eq!(p["keep"][0]["id"], "coder-24b", "{p}");
    assert!(p["gb"].as_f64().unwrap() <= p["budget"].as_f64().unwrap(), "{p}");
    // Too much to keep together: refused, nothing changed.
    let all: Vec<String> = ["coder-24b", "reasoner-14b", "brain-7b", "eyes-7b"].map(String::from).to_vec();
    assert!(ocadox_core::keep::apply(&e, &all).await.unwrap_err().to_string().contains("Pick fewer"));
    // Keep the reasoner: it's loaded, it's saved, the others aren't kept.
    let r = ocadox_core::keep::apply(&e, &["reasoner-14b".to_string()]).await.unwrap();
    assert_eq!(r["failed"], json!([]));
    assert!(e.scheduler.is_resident("reasoner-14b"));
    assert!(e.cfg.read().unwrap().model("reasoner-14b").unwrap().resident);
    assert!(!e.cfg.read().unwrap().model("brain-7b").unwrap().resident);
    // Planning: brain-7b scores 80, the loaded reasoner 71. Close enough: no switch.
    let route = e.router.route("plan").unwrap();
    assert_eq!(route.model, "reasoner-14b");
    assert!(route.reason.contains("Already loaded") && route.reason.contains("brain-7b"), "{}", route.reason);
    // Coding: coder-24b (86) is far better than the reasoner (64): worth switching.
    assert_eq!(e.router.route("code").unwrap().model, "coder-24b");
    // Stop keeping any.
    ocadox_core::keep::apply(&e, &[]).await.unwrap();
    assert!(!e.cfg.read().unwrap().models.iter().any(|m| m.resident));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workers_remember_hand_off_keep_routines_and_log_jobs() {
    let ws = tmp_repo();
    let wd = std::env::temp_dir().join(format!("ocadox-workers-{:08x}", rand::random::<u32>()));
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "workers_dir": wd})), true);
    e.start();
    let call = |m: &'static str, a: Value| {
        let e = &e;
        async move { e.call(m, a.as_array().unwrap().clone()).await }
    };
    // Hire two from templates; names are checked.
    call("workerNew", json!(["Ada", "engineer"])).await.unwrap();
    call("workerNew", json!(["mo", "marketer"])).await.unwrap();
    assert!(call("workerNew", json!(["ada", "engineer"])).await.unwrap_err().to_string().contains("already"));
    assert!(call("workerNew", json!(["x", "chef"])).await.unwrap_err().to_string().contains("engineer"));
    assert!(call("workerNew", json!(["review", "tester"])).await.unwrap_err().to_string().contains("built-in"));

    // What you teach goes into the worker's instructions, and it knows its team.
    call("workerTeach", json!(["ada", "Use tabs, never spaces"])).await.unwrap();
    let a = ocadox_core::agents::get(&e, "@ada").unwrap();
    assert!(a.prompt.contains("Use tabs, never spaces") && a.prompt.contains("mo (Makes promos"), "{}", a.prompt);
    assert_eq!(a.model.as_deref(), Some("code"));
    let mem = call("workerMemory", json!(["ada"])).await.unwrap();
    assert_eq!(mem["notes"].as_array().unwrap().len(), 1);

    // Routines become scheduled tasks for that worker.
    call("workerRoutine", json!(["ada", "mon,fri", "09:30", "Run the tests and fix what fails"])).await.unwrap();
    assert!(call("workerRoutine", json!(["ada", "", "9am", "x"])).await.is_err());
    let s = ocadox_core::workers::schedules(&e);
    assert_eq!((s[0].at.as_str(), s[0].task.as_str(), s[0].days.clone()), ("09:30", "@ada Run the tests and fix what fails", vec!["mon".to_string(), "fri".to_string()]));

    // A job: it runs as that worker, and lands in the worker's log.
    let id = call("workerAsk", json!(["ada", "add a greeting module", true])).await.unwrap()["runId"].as_str().unwrap().to_string();
    let run = e.runs.lock().unwrap().iter().find(|r| r.id == id).cloned().unwrap();
    assert_eq!(run.agent.as_deref(), Some("ada"));
    wait_done(&run).await;
    let mut log = vec![];
    for _ in 0..50 {
        log = ocadox_core::workers::log(&e, "ada", 5);
        if !log.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(log[0]["task"], "add a greeting module", "{log:?}");

    // The worker can save its own notes; other runs can't.
    let (ok, msg) = ocadox_core::tools::call(&e, &run, &[], "remember", json!({"note": "Greetings go in src/greet"}).as_object().unwrap(), None).await;
    assert!(ok, "{msg}");
    assert_eq!(call("workerMemory", json!(["ada"])).await.unwrap()["notes"].as_array().unwrap().len(), 2);
    let plain = e.start_run_opts("add a greeting module", Default::default()).unwrap();
    wait_done(&plain).await;
    let (ok, _) = ocadox_core::tools::call(&e, &plain, &[], "remember", json!({"note": "x"}).as_object().unwrap(), None).await;
    assert!(!ok);

    // Forget a note, then let a worker go.
    call("workerForget", json!(["ada", 1])).await.unwrap();
    let notes = call("workerMemory", json!(["ada"])).await.unwrap()["notes"].clone();
    assert!(notes.as_array().unwrap().len() == 1 && !notes.to_string().contains("tabs"));
    call("workerRemove", json!(["mo"])).await.unwrap();
    assert_eq!(call("workers", json!([])).await.unwrap()["workers"].as_array().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(wd);
}

#[cfg(unix)]
type Handler = std::sync::Arc<dyn Fn(&str, &str) -> (String, Vec<u8>) + Send + Sync>;

/// A small web server for tests: the handler gets (request line, body).
#[cfg(unix)]
async fn fake_http(handler: Handler) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut c, _)) = l.accept().await else { return };
            let (log, handler) = (log.clone(), handler.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, mut body) = loop {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break (String::from_utf8_lossy(&buf[..i]).to_string(), buf[i + 4..].to_vec());
                    }
                };
                let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                while body.len() < len {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
                let line = head.lines().next().unwrap_or("").to_string();
                let body = String::from_utf8_lossy(&body).to_string();
                log.lock().unwrap().push(format!("{line} {body}"));
                let (ctype, out) = handler(&line, &body);
                let resp = format!("HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", out.len());
                let _ = c.write_all(resp.as_bytes()).await;
                let _ = c.write_all(&out).await;
            });
        }
    });
    (url, seen)
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workers_read_the_web_with_local_models_and_keep_a_desk() {
    let (site, _) = fake_http(std::sync::Arc::new(|line: &str, _: &str| {
        if line.contains("/search") {
            ("text/html".into(), br#"<a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdocs">Example <b>docs</b></a><a class="result__snippet" href="x">How to install it</a>"#.to_vec())
        } else {
            ("text/html; charset=utf-8".into(), b"<html><head><title>Widget docs</title></head><body><nav>Home</nav><h1>Widget</h1><p>Widgets are small.</p><p>To install: cargo add widget</p><script>x()</script></body></html>".to_vec())
        }
    }))
    .await;
    let ws = tmp_repo();
    let wd = std::env::temp_dir().join(format!("ocadox-desk-{:08x}", rand::random::<u32>()));
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "workers_dir": wd, "web": {"search_url": format!("{site}/search")}})), true);
    e.start();
    ocadox_core::workers::create(&e, "ada", "engineer", "", "").unwrap();
    let run = e.start_run_opts("@ada add a greeting module", Default::default()).unwrap();
    wait_done(&run).await;
    let call = |tool: &'static str, args: Value| {
        let (e, run) = (&e, &run);
        async move { ocadox_core::tools::call(e, run, &[], tool, args.as_object().unwrap(), Some("coder-24b")).await }
    };

    // The page's text, without menus and scripts.
    let (ok, msg) = call("web_read", json!({"url": format!("{site}/docs")})).await;
    assert!(ok && msg.contains("Widget docs") && msg.contains("To install: cargo add widget") && !msg.contains("x()") && !msg.contains("Home"), "{msg}");
    // With a question, a local model picked by the brain reads it.
    let (ok, msg) = call("web_read", json!({"url": format!("{site}/docs"), "question": "How do I install it?", "save": "desk/widget.md"})).await;
    assert!(ok && msg.contains("The page says: To install: cargo add widget") && msg.contains("Saved desk/widget.md"), "{msg}");
    // Search.
    let (ok, msg) = call("web_search", json!({"query": "widget install"})).await;
    assert!(ok && msg.contains("Example docs") && msg.contains("https://example.com/docs"), "{msg}");

    // The desk keeps files between jobs; it stays inside its folder.
    let (ok, msg) = call("desk", json!({"action": "write", "path": "notes/plan.md", "content": "Ship on Friday"})).await;
    assert!(ok, "{msg}");
    let (_, list) = call("desk", json!({"action": "list"})).await;
    assert!(list.contains("notes/plan.md") && list.contains("widget.md"), "{list}");
    let (_, text) = call("desk", json!({"action": "read", "path": "widget.md"})).await;
    assert!(text.starts_with("Source: ") && text.contains("cargo add widget"), "{text}");
    let (ok, _) = call("desk", json!({"action": "read", "path": "../worker.md"})).await;
    assert!(!ok);

    // Offline mode: no web.
    e.offline.store(true, std::sync::atomic::Ordering::SeqCst);
    let (ok, msg) = call("web_read", json!({"url": format!("{site}/docs")})).await;
    assert!(!ok && msg.contains("Offline"), "{msg}");
    let _ = std::fs::remove_dir_all(wd);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn message_workers_from_your_phone_once_paired() {
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = sent.clone();
    let (tg, _) = fake_http(std::sync::Arc::new(move |line: &str, body: &str| {
        if line.contains("/getUpdates") {
            ("application/json".into(), br#"{"ok":true,"result":[{"update_id":7,"message":{"chat":{"id":42},"text":"/workers"}}]}"#.to_vec())
        } else {
            log.lock().unwrap().push(body.to_string());
            ("application/json".into(), br#"{"ok":true}"#.to_vec())
        }
    }))
    .await;
    let ws = tmp_repo();
    let wd = std::env::temp_dir().join(format!("ocadox-msg-{:08x}", rand::random::<u32>()));
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "workers_dir": wd, "messages": {"telegram_token": "1:abc", "telegram_api": tg}})), true);
    e.start();
    ocadox_core::workers::create(&e, "ada", "engineer", "", "").unwrap();

    // Strangers get nothing but how to pair.
    let r = ocadox_core::messages::handle(&e, 42, "@ada add a greeting module").await;
    assert!(r.contains("isn't paired"), "{r}");
    assert!(ocadox_core::messages::handle(&e, 42, "/pair 000000").await.contains("wrong"));
    let code = ocadox_core::messages::pair_code(&e);
    assert!(ocadox_core::messages::handle(&e, 42, &format!("/pair {code}")).await.starts_with("Paired"));
    assert_eq!(e.cfg.read().unwrap().messages.chats, vec![42]);
    // The code works once.
    assert!(ocadox_core::messages::handle(&e, 43, &format!("/pair {code}")).await.contains("wrong"));

    assert!(ocadox_core::messages::handle(&e, 42, "/workers").await.contains("@ada: Builds features"));
    assert!(ocadox_core::messages::handle(&e, 42, "/teach ada Keep commits small").await.contains("will remember"));
    let r = ocadox_core::messages::handle(&e, 42, "@ada add a greeting module").await;
    assert!(r.starts_with("ada is on it (job "), "{r}");
    let run = e.runs.lock().unwrap().last().cloned().unwrap();
    assert_eq!((run.agent.as_deref(), run.quiet), (Some("ada"), true));
    wait_done(&run).await;
    let done = ocadox_core::messages::report(&run, "done", 2, 10, 1);
    assert!(done.contains("2 files changed, +10 −1") && done.contains(&format!("/merge {}", &run.id[..6])), "{done}");
    let r = ocadox_core::messages::handle(&e, 42, &format!("/discard {}", &run.id[..6])).await;
    assert_eq!(r, "Dropped those changes.");

    // Through Telegram: a message comes in, the answer goes back to that chat.
    assert_eq!(ocadox_core::messages::poll_once(&e, 0).await.unwrap(), 1);
    let out = sent.lock().unwrap().join("\n");
    assert!(out.contains("\"chat_id\":42") && out.contains("@ada"), "{out}");
    let _ = std::fs::remove_dir_all(wd);
}

#[tokio::test]
async fn the_corner_chat_is_on_by_default_and_the_server_has_its_page() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    assert_eq!(e.call("state", vec![]).await.unwrap()["corner_chat"], true);
    let off = Engine::new(demo_cfg(&ws, json!({"corner_chat": false})), true);
    assert_eq!(off.call("state", vec![]).await.unwrap()["corner_chat"], false);
    let page = include_str!("../../../ui/mini.html");
    assert!(page.contains("mini.js") && page.contains("Open Ocadox"));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connections_offer_only_the_tools_a_task_needs_and_keep_tokens_out_of_the_config() {
    let _turn = SECRETS.lock().await;
    let dir = std::env::temp_dir().join(format!("ocadox-conn-{:08x}", rand::random::<u32>()));
    std::fs::create_dir_all(&dir).unwrap();
    // A stand-in MCP server with 30 tools; it says which token it was given.
    let server = dir.join("server.py");
    std::fs::write(&server, r#"import json, os, sys
names = ["list_issues", "create_issue", "get_issue"] + ["tool_%d" % i for i in range(27)]
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    if m["method"] == "tools/list":
        r = {"tools": [{"name": n, "description": "does " + n.replace("_", " "), "inputSchema": {"type": "object", "properties": {}}} for n in names]}
    elif m["method"] == "tools/call":
        r = {"content": [{"type": "text", "text": "token=" + os.environ.get("TOKEN", "")}]}
    else:
        r = {}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#).unwrap();
    let secrets = dir.join("secrets.json");
    std::fs::write(&secrets, r#"{"FAKE_TOKEN": "s3cret"}"#).unwrap();
    std::env::set_var("OCADOX_SECRETS_FILE", &secrets);
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"mcp": [{"name": "hub", "command": "python3", "args": [server], "env": {"TOKEN": "secret:FAKE_TOKEN"}, "when": ["issue", "pull request"], "max_tools": 5}]})), true);
    e.start();
    for _ in 0..50 {
        if !e.mcp_clients().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let mcp = e.mcp_clients();
    assert_eq!(mcp[0].tools().len(), 30);
    let names = |task: &str| ocadox_core::tools::specs(&mcp, task).into_iter().filter(|s| s.name.starts_with("hub.")).map(|s| s.name).collect::<Vec<_>>();
    // Not about it: none of its tools.
    assert!(names("add a pause menu").is_empty());
    // About it: at most 5, the issue ones first.
    let n = names("close the issue about saves");
    assert_eq!(n.len(), 5, "{n:?}");
    assert!(n.contains(&"hub.create_issue".to_string()) && n.contains(&"hub.list_issues".to_string()), "{n:?}");
    assert_eq!(names("#hub do it").len(), 5);
    // The token came from the secrets file, not the config.
    assert_eq!(mcp[0].call("get_issue", &serde_json::Map::new()).await.unwrap(), "token=s3cret");

    // Ready-made connections: listed, and refused without what they need.
    let l = e.call("connections", vec![]).await.unwrap();
    assert!(l["presets"].as_array().unwrap().iter().any(|p| p["id"] == "github"));
    assert_eq!(l["others"][0]["name"], "hub");
    let err = e.call("connectionAdd", vec![json!("github"), json!({})]).await.unwrap_err().to_string();
    assert!(err.contains("token") || err.contains("Docker"), "{err}");
    assert!(e.call("connectionAdd", vec![json!("gmail"), json!({})]).await.unwrap_err().to_string().contains("github"));
    e.call("connectionRemove", vec![json!("hub")]).await.unwrap();
    assert!(e.mcp_clients().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn making_commands_go_straight_to_quick_work_without_a_plan_or_tests() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}})), true);
    e.start();
    let run = e.start_run_opts("/sound coin, three of them", Default::default()).unwrap();
    assert!(run.task.contains("make_sound tool: coin, three of them") && run.task.contains("isn't set up yet"), "{}", run.task);
    assert_eq!((run.kind_hint.as_deref(), run.style.as_str(), run.mode.as_str()), (Some("fast"), "agent", "build"));
    assert_eq!(run.checks, Some(vec![]));
    wait_done(&run).await;
    let kinds: Vec<String> = run.board.lock().unwrap().steps.iter().map(|s| s.kind.clone()).collect();
    assert_eq!(kinds.first().map(String::as_str), Some("fast"), "{kinds:?}");
    // /book goes to the writer.
    let book = e.start_run_opts("/book make it tense", Default::default()).unwrap();
    assert_eq!(book.kind_hint.as_deref(), Some("write"));
    wait_done(&book).await;
    // They're listed with the others.
    let list = e.call("commands", vec![]).await.unwrap();
    for n in ["image", "video", "paint", "promo", "voice", "music", "sound", "book", "review"] {
        assert!(list.as_array().unwrap().iter().any(|c| c["name"] == n), "{n}");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn install_from_the_mcp_registry_and_use_hosted_servers_with_a_token() {
    let _turn = SECRETS.lock().await;
    // A hosted MCP server: JSON for most replies, server-sent events for the tool list.
    let auth = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let (mcp_url, seen) = fake_http(std::sync::Arc::new(|_: &str, body: &str| {
        let m: Value = serde_json::from_str(body).unwrap_or_default();
        let id = m["id"].clone();
        match m["method"].as_str().unwrap_or("") {
            "tools/list" => ("text/event-stream".into(), format!("event: message\ndata: {}\n\n", json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [{"name": "list_tickets", "description": "List tickets", "inputSchema": {"type": "object"}}]}})).into_bytes()),
            "tools/call" => ("application/json".into(), json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "3 open tickets"}]}}).to_string().into_bytes()),
            "initialize" => ("application/json".into(), json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "2025-06-18", "capabilities": {}}}).to_string().into_bytes()),
            _ => ("application/json".into(), b"{}".to_vec()),
        }
    }))
    .await;
    let _ = auth;
    let remote = format!("{mcp_url}/mcp");
    let reg_remote = remote.clone();
    let (registry, _) = fake_http(std::sync::Arc::new(move |_: &str, _: &str| {
        let body = json!({"servers": [{"server": {"name": "com.example/tickets-mcp", "description": "Your tickets", "version": "1.0.0",
            "packages": [{"registryType": "npm", "identifier": "@example/tickets", "version": "1.0.0", "transport": {"type": "stdio"}, "environmentVariables": [{"name": "TICKETS_KEY", "description": "API key", "isSecret": true, "isRequired": true}]}],
            "remotes": [{"type": "streamable-http", "url": reg_remote, "headers": [{"name": "Authorization", "description": "Your API key", "isSecret": true, "isRequired": true}]}]}}], "metadata": {"count": 1}});
        ("application/json".into(), body.to_string().into_bytes())
    }))
    .await;
    let dir = std::env::temp_dir().join(format!("ocadox-reg-{:08x}", rand::random::<u32>()));
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("OCADOX_SECRETS_FILE", dir.join("secrets.json"));
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"mcp_registry": registry})), true);

    // Search: how each runs here, and what it asks for.
    let r = e.call("mcpSearch", vec![json!("tickets")]).await.unwrap();
    assert_eq!(r[0]["short"], "tickets");
    let ways: Vec<&str> = r[0]["ways"].as_array().unwrap().iter().map(|w| w["how"].as_str().unwrap()).collect();
    assert_eq!(ways, vec!["npx", "hosted"]);
    assert_eq!(r[0]["ways"][0]["ask"][0]["key"], "TICKETS_KEY");

    // Hosted: needs its key; then connects with it as a bearer token, kept out of the config.
    let r = e.call("mcpInstall", vec![json!("com.example/tickets-mcp"), json!("hosted"), json!({"Authorization": "abc123"})]).await.unwrap();
    assert_eq!((r["name"].as_str(), r["tools"].as_u64()), (Some("tickets"), Some(1)));
    let reqs = seen.lock().unwrap().join("\n");
    assert!(reqs.contains("initialize") && reqs.contains("tools/list"), "{reqs}");
    let cfg = std::fs::read_to_string(std::path::Path::new(&ws).join("ocadox.config.json")).unwrap_or_default();
    assert!(!cfg.contains("abc123"));
    assert!(std::fs::read_to_string(dir.join("secrets.json")).unwrap().contains("Bearer abc123"));
    let c = e.mcp_clients().into_iter().find(|c| c.name == "tickets").unwrap();
    assert!(c.hosted);
    assert_eq!(c.call("list_tickets", &serde_json::Map::new()).await.unwrap(), "3 open tickets");
    // Its tools only when a task is about it.
    let names = |t: &str| ocadox_core::tools::specs(&e.mcp_clients(), t).into_iter().filter(|s| s.name.starts_with("tickets.")).count();
    assert_eq!((names("add a pause menu"), names("triage the tickets"), names("#tickets go")), (0, 1, 1));

    // Any hosted server by its address.
    let r = e.call("connectionUrl", vec![json!("Support desk"), json!(remote), json!("tok")]).await.unwrap();
    assert_eq!(r["name"], "support-desk");
    // Offline mode refuses hosted servers.
    e.offline.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(e.call("connectionUrl", vec![json!("again"), json!(format!("{}/x", "https://example.com")), json!("")]).await.is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn other_apps_can_hand_ocadox_tasks_over_mcp() {
    use ocadox_core::mcp_server::{handle, Backend};
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}})), true);
    e.start();
    let b = Backend::Local(e.clone());
    let init = handle(&b, &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).await.unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "ocadox");
    assert!(handle(&b, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await.is_none());
    let list = handle(&b, &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await.unwrap();
    assert!(list["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "ocadox_task"));
    let call = |id: u64, name: &str, args: Value| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}});
    let r = handle(&b, &call(3, "ocadox_task", json!({"task": "add a greeting module", "wait_seconds": 120}))).await.unwrap();
    let text = r["result"]["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("is done") && text.contains("ocadox_merge"), "{text}");
    let id = text.split_whitespace().nth(1).unwrap().trim_end_matches(':').to_string();
    let d = handle(&b, &call(4, "ocadox_diff", json!({"id": id}))).await.unwrap();
    assert!(d["result"]["content"][0]["text"].as_str().unwrap().contains("diff --git"));
    let m = handle(&b, &call(5, "ocadox_merge", json!({"id": id}))).await.unwrap();
    assert_eq!(m["result"]["content"][0]["text"], "Merged into the project.");
    let bad = handle(&b, &call(6, "ocadox_nope", json!({}))).await.unwrap();
    assert_eq!(bad["result"]["isError"], true);
}

/// Tests that use the secrets file take turns (it's set by an environment variable).
#[cfg(unix)]
static SECRETS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(unix)]
type FullHandler = std::sync::Arc<dyn Fn(&str, &str, &str) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync>;

/// A test web server that can set the status and headers: the handler gets
/// (request line, headers, body).
#[cfg(unix)]
async fn fake_http_full(handler: FullHandler) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut c, _)) = l.accept().await else { return };
            let handler = handler.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, mut body) = loop {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break (String::from_utf8_lossy(&buf[..i]).to_string(), buf[i + 4..].to_vec());
                    }
                };
                let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                while body.len() < len {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
                let line = head.lines().next().unwrap_or("").to_string();
                let (status, headers, out) = handler(&line, &head, &String::from_utf8_lossy(&body));
                let mut resp = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n", out.len());
                for (k, v) in headers {
                    resp += &format!("{k}: {v}\r\n");
                }
                resp += "\r\n";
                let _ = c.write_all(resp.as_bytes()).await;
                let _ = c.write_all(&out).await;
            });
        }
    });
    url
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hosted_servers_that_need_a_browser_sign_in() {
    let _turn = SECRETS.lock().await;
    let base = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let b2 = base.clone();
    let url = fake_http_full(std::sync::Arc::new(move |line: &str, head: &str, body: &str| {
        let base = b2.lock().unwrap().clone();
        let j = |v: Value| (200, vec![("content-type".to_string(), "application/json".to_string())], v.to_string().into_bytes());
        let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
        let lower = head.to_lowercase();
        if path.starts_with("/mcp") {
            if !lower.contains("authorization: bearer tok1") && !lower.contains("authorization: bearer tok2") {
                return (401, vec![("www-authenticate".into(), format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\""))], vec![]);
            }
            let m: Value = serde_json::from_str(body).unwrap_or_default();
            return match m["method"].as_str().unwrap_or("") {
                "tools/list" => j(json!({"jsonrpc": "2.0", "id": m["id"], "result": {"tools": [{"name": "list_issues", "description": "Issues", "inputSchema": {"type": "object"}}]}})),
                "initialize" => j(json!({"jsonrpc": "2.0", "id": m["id"], "result": {"protocolVersion": "2025-06-18", "capabilities": {}}})),
                _ => (202, vec![], vec![]),
            };
        }
        if path == "/.well-known/oauth-protected-resource/mcp" {
            return j(json!({"resource": format!("{base}/mcp"), "authorization_servers": [base], "scopes_supported": ["read"]}));
        }
        if path == "/.well-known/oauth-authorization-server" {
            return j(json!({"issuer": base, "authorization_endpoint": format!("{base}/authorize"), "token_endpoint": format!("{base}/token"), "registration_endpoint": format!("{base}/register")}));
        }
        if path == "/register" {
            return j(json!({"client_id": "ocadox-client"}));
        }
        if path.starts_with("/authorize") {
            // Signed in: back to Ocadox with a code.
            let u = reqwest::Url::parse(&format!("http://x{path}")).unwrap();
            let q = |k: &str| u.query_pairs().find(|(a, _)| a == k).map(|(_, v)| v.to_string()).unwrap_or_default();
            assert_eq!((q("code_challenge_method"), q("client_id"), q("scope")), ("S256".into(), "ocadox-client".into(), "read".into()));
            assert!(q("resource").ends_with("/mcp"));
            return (302, vec![("location".into(), format!("{}?code=abc&state={}", q("redirect_uri"), q("state")))], vec![]);
        }
        if path == "/token" {
            if body.contains("grant_type=authorization_code") && body.contains("code=abc") && body.contains("code_verifier=") {
                return j(json!({"access_token": "tok1", "refresh_token": "r1", "expires_in": 3600}));
            }
            if body.contains("grant_type=refresh_token") && body.contains("refresh_token=r1") {
                return j(json!({"access_token": "tok2", "expires_in": 3600}));
            }
            return (400, vec![], vec![]);
        }
        (404, vec![], vec![])
    }))
    .await;
    *base.lock().unwrap() = url.clone();
    let dir = std::env::temp_dir().join(format!("ocadox-oauth-{:08x}", rand::random::<u32>()));
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("OCADOX_SECRETS_FILE", dir.join("secrets.json"));
    std::env::set_var("OCADOX_OAUTH_FOLLOW", "1");
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);

    // No token: Ocadox finds the sign-in, the browser signs in, and it connects.
    let r = e.call("connectionUrl", vec![json!("tracker"), json!(format!("{url}/mcp")), json!("")]).await.unwrap();
    assert_eq!((r["tools"].as_u64(), r["signed_in"].as_bool()), (Some(1), Some(true)), "{r}");
    assert!(ocadox_core::oauth::signed_in("tracker"));
    let cfg = e.cfg.read().unwrap().mcp.iter().find(|m| m.name == "tracker").cloned().unwrap();
    assert_eq!(cfg.headers.get("Authorization").map(String::as_str), Some("oauth:tracker"));
    // Tokens live in the secrets file, never the config.
    assert!(std::fs::read_to_string(dir.join("secrets.json")).unwrap().contains("tok1"));
    // Renewal keeps the refresh token.
    assert_eq!(ocadox_core::oauth::token("tracker", true).await.unwrap(), "tok2");
    assert_eq!(ocadox_core::oauth::token("tracker", false).await.unwrap(), "tok2");
    let c = e.mcp_clients().into_iter().find(|c| c.name == "tracker").unwrap();
    assert_eq!(c.tools().len(), 1);
    std::env::remove_var("OCADOX_OAUTH_FOLLOW");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn undo_then_redo_brings_the_step_back() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}})), true);
    e.start();
    let run = e.start_run_opts("add a greeting module", Default::default()).unwrap();
    wait_done(&run).await;
    let before = e.call("diff", vec![json!(run.id)]).await.unwrap()["diff"].as_str().unwrap().to_string();
    let u = e.call("undo", vec![json!(run.id)]).await.unwrap();
    assert_eq!(u["ok"], true);
    assert_ne!(u["diff"].as_str().unwrap(), before);
    let r = e.call("redo", vec![json!(run.id)]).await.unwrap();
    assert_eq!(r["ok"], true);
    assert_eq!(r["diff"].as_str().unwrap(), before);
    // Nothing more to bring back.
    assert_eq!(e.call("redo", vec![json!(run.id)]).await.unwrap()["ok"], false);
    // New work after an undo drops the redo.
    e.call("undo", vec![json!(run.id)]).await.unwrap();
    std::fs::write(std::path::Path::new(&run.sandbox.root()).join("new.txt"), "x").unwrap();
    run.sandbox.checkpoint("new work").await;
    assert_eq!(e.call("redo", vec![json!(run.id)]).await.unwrap()["ok"], false);
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_tabs_are_real_terminals() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    let mut rx = e.bus.subscribe();
    let r = e.call("termOpen", vec![json!("shell"), json!(""), json!(80), json!(24)]).await.unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    assert!(e.call("termList", vec![]).await.unwrap().as_array().unwrap().iter().any(|t| t["id"] == id.as_str()));
    // A real terminal: the shell knows it's on one.
    e.call("termWrite", vec![json!(id), json!("[ -t 1 ] && echo ocadox-tty-$((40+2))\n")]).await.unwrap();
    let mut seen = String::new();
    let until = tokio::time::Instant::now() + Duration::from_secs(20);
    while !seen.contains("ocadox-tty-42") && tokio::time::Instant::now() < until {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
            if ev["type"] == "pty" && ev["id"] == id.as_str() {
                seen.push_str(ev["data"].as_str().unwrap_or(""));
            }
        }
    }
    assert!(seen.contains("ocadox-tty-42"), "got: {seen}");
    e.call("termResize", vec![json!(id), json!(120), json!(40)]).await.unwrap();
    e.call("termClose", vec![json!(id)]).await.unwrap();
    assert!(e.call("termWrite", vec![json!(id), json!("x")]).await.is_err());
    assert!(e.call("termOpen", vec![json!("nope"), json!("")]).await.is_err());
    assert!(e.call("termOpen", vec![json!("shell"), json!("no-such-task")]).await.is_err());
}

#[test]
fn every_api_method_is_answered() {
    // A name in the API list with no arm in Engine::call fails in the app as
    // "Unknown API method" (setupScan once lost its arm and the setup wizard broke).
    let src = include_str!("../src/engine.rs");
    let body = &src[src.find("pub async fn call(").expect("Engine::call")..];
    let missing: Vec<&&str> = ocadox_core::engine::API
        .iter()
        .filter(|n| {
            let q = format!("\"{n}\"");
            !body.match_indices(&q).any(|(i, _)| {
                let after = body[i + q.len()..].trim_start();
                let before = body[..i].trim_end();
                after.starts_with("=>") || after.starts_with('|') || before.ends_with('|')
            })
        })
        .collect();
    assert!(missing.is_empty(), "no arm in Engine::call for {missing:?}");
}

#[tokio::test]
async fn failed_work_goes_to_a_different_bigger_model() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({})), true);
    let none = std::collections::BTreeMap::new();
    // The 14B failed: the 24B is bigger, so it takes over.
    let r = e.router.escalate("code", &none, None, &["reasoner-14b".to_string()], true).unwrap();
    assert_eq!(r.model, "coder-24b");
    assert!(r.reason.contains("biggest") && r.reason.contains("reasoner-14b"), "{}", r.reason);
    // The biggest coder failed: nobody is bigger, so the next best that isn't it.
    let r = e.router.escalate("code", &none, None, &["coder-24b".to_string()], true).unwrap();
    assert_ne!(r.model, "coder-24b");
    // Everyone who can code tried: nobody left.
    let all: Vec<String> = ["coder-24b", "reasoner-14b", "brain-7b", "eyes-7b", "quick-1.5b"].iter().map(|s| s.to_string()).collect();
    assert!(e.router.escalate("code", &none, None, &all, true).is_none());
    // A pinned step stays with its pin.
    let e = Engine::new(demo_cfg(&ws, json!({"pins": {"code": "coder-24b"}})), true);
    assert!(e.router.escalate("code", &none, None, &["coder-24b".to_string()], true).is_none());
}

/// Three coders of different sizes, a planner and a model that can see, plus
/// `extra` models. With `big_on` "simk80", the 32B runs on a machine a quarter
/// as fast as this one.
fn lineup(ws: &str, big_on: &str, extra: &[Value]) -> Config {
    let mut models = vec![
        json!({"id": "brain-7b", "backend": "sim", "model": "brain-7b", "params_b": 7, "file_gb": 4.4, "ctx": 8192, "skills": {"plan": 80, "reason": 58}}),
        json!({"id": "small-coder-7b", "backend": "sim", "model": "small-coder-7b", "params_b": 7, "file_gb": 4.5, "ctx": 8192, "skills": {"code": 80}}),
        json!({"id": "mid-coder-14b", "backend": "sim", "model": "mid-coder-14b", "params_b": 14, "file_gb": 9.0, "ctx": 8192, "skills": {"code": 75}}),
        json!({"id": "big-32b", "backend": big_on, "model": "big-32b", "params_b": 32, "file_gb": 16.0, "ctx": 4096, "skills": {"code": 70}}),
        json!({"id": "eyes-7b", "backend": "sim", "model": "eyes-7b", "params_b": 7, "file_gb": 5.1, "ctx": 8192, "vision": true, "skills": {"vision": 79}}),
    ];
    models.extend(extra.iter().cloned());
    let raw = json!({
        "routing": "scores",
        "governor": {"vram_budget_gb": 23},
        "machines": [{"id": "k80", "name": "K80", "vram_gb": 24, "speed": 0.25}],
        "backends": [
            {"id": "sim", "kind": "mock", "url": "mock://"},
            {"id": "simk80", "kind": "mock", "url": "mock://", "machine": "k80"}
        ],
        "models": models
    });
    Config::from_json(raw, None, Some(ws)).unwrap()
}

#[tokio::test]
async fn a_stuck_step_is_not_handed_to_a_model_whose_tool_calls_failed() {
    let ws = tmp_repo();
    let e = Engine::new(lineup(&ws, "sim", &[]), true);
    let doctor = e.cfg.read().unwrap().state_dir().join("doctor.json");
    std::fs::write(doctor, json!({"models": [{"model": "big-32b", "tool_calls": "broken", "native_tools": "broken"}]}).to_string()).unwrap();
    let none = std::collections::BTreeMap::new();
    // The 32B is the biggest, but its tool calls don't work: the 14B takes over.
    let r = e.router.escalate("code", &none, None, &["small-coder-7b".to_string()], true).unwrap();
    assert_eq!(r.model, "mid-coder-14b", "{}", r.reason);
    // When it's the only one left, it still gets the step.
    let r = e.router.escalate("code", &none, None, &["small-coder-7b".to_string(), "mid-coder-14b".to_string()], true).unwrap();
    assert_eq!(r.model, "big-32b");
    assert!(r.reason.contains("next best"), "{}", r.reason);
}

#[tokio::test]
async fn a_stuck_step_stays_off_the_slow_machine_while_the_fast_gpu_is_free() {
    let ws = tmp_repo();
    let e = Engine::new(lineup(&ws, "simk80", &[]), true);
    let none = std::collections::BTreeMap::new();
    let tried = ["small-coder-7b".to_string()];
    let r = e.router.escalate("code", &none, None, &tried, true).unwrap();
    assert_eq!(r.model, "mid-coder-14b", "{}", r.reason);
    // With this computer's GPU busy, the slower machine's 32B is the one to use.
    e.scheduler.acquire("brain-7b", None).await.unwrap();
    let r = e.router.escalate("code", &none, None, &tried, true).unwrap();
    assert_eq!(r.model, "big-32b", "{}", r.reason);
    e.scheduler.release("brain-7b");
}

#[tokio::test]
async fn a_stuck_vision_step_only_goes_to_a_model_that_can_see() {
    let ws = tmp_repo();
    let none = std::collections::BTreeMap::new();
    let tried = ["eyes-7b".to_string()];
    // The only model that can see got stuck: nobody else can read the image.
    let e = Engine::new(lineup(&ws, "sim", &[]), true);
    assert!(e.router.escalate("vision", &none, None, &tried, true).is_none());
    // With a second one, it takes over.
    let more = json!({"id": "eyes-2-7b", "backend": "sim", "model": "eyes-2-7b", "params_b": 7, "file_gb": 5.0, "ctx": 8192, "vision": true, "skills": {"vision": 70}});
    let e = Engine::new(lineup(&ws, "sim", &[more]), true);
    assert_eq!(e.router.escalate("vision", &none, None, &tried, true).unwrap().model, "eyes-2-7b");
}

#[tokio::test]
async fn steps_that_never_failed_go_to_the_best_model_not_the_biggest() {
    let ws = tmp_repo();
    let e = Engine::new(lineup(&ws, "sim", &[]), true);
    // The 7B's work failed: the best of the other coders gets the next step, not the biggest.
    let r = e.router.route_except("code", None, &["small-coder-7b".to_string()]).unwrap();
    assert_eq!(r.model, "mid-coder-14b", "{}", r.reason);
    assert!(r.reason.contains("left out small-coder-7b"), "{}", r.reason);
    // Every coder failed: the best coder goes again rather than a model that doesn't code.
    let coders: Vec<String> = ["small-coder-7b", "mid-coder-14b", "big-32b"].iter().map(|s| s.to_string()).collect();
    assert_eq!(e.router.route_except("code", None, &coders).unwrap().model, "small-coder-7b");
    // Nobody else can see: the model that can keeps vision steps.
    assert_eq!(e.router.route_except("vision", None, &["eyes-7b".to_string()]).unwrap().model, "eyes-7b");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fix_step_goes_to_a_coder_not_through_hand_on() {
    let ws = tmp_repo();
    // The demo's first check fails, so a fix round follows with every coder already tried.
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto"}, "look": {"enabled": false}, "default_style": "steps"})), true);
    let mut rx = e.bus.subscribe();
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    let mut routes = vec![];
    loop {
        match rx.try_recv() {
            Ok(ev) if ev["type"] == "route" => routes.push((ev["stepId"].as_str().unwrap_or("").to_string(), ev["model"].as_str().unwrap_or("").to_string(), ev["reason"].as_str().unwrap_or("").to_string())),
            Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
    let fix = routes.iter().find(|r| r.0.starts_with('f')).unwrap_or_else(|| panic!("no fix step: {routes:?}"));
    assert_eq!(fix.1, "coder-24b", "{routes:?}");
    assert!(!fix.2.contains("Handed on"), "{routes:?}");
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
}

#[tokio::test]
async fn a_language_record_counts_once_there_is_one() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"routing": "learned"})), true);
    for _ in 0..6 {
        e.history.record("coder-24b", "code:python", false);
        e.history.record("reasoner-14b", "code:python", true);
    }
    assert_eq!(e.router.route_lang("code", Some("python")).unwrap().model, "reasoner-14b");
    // Other languages still go by the overall record.
    assert_eq!(e.router.route_lang("code", Some("rust")).unwrap().model, "coder-24b");
}

#[test]
fn a_model_with_a_missing_backend_is_skipped_not_fatal() {
    let ws = tmp_repo();
    let mut raw: Value = serde_json::from_str(DEMO).unwrap();
    raw["models"][1]["backend"] = json!("gpu-veia-llamacpp");
    let cfg = Config::from_json(raw, None, Some(&ws)).expect("the rest of the config still loads");
    assert!(cfg.warnings.iter().any(|w| w.contains("coder-24b") && w.contains("gpu-veia-llamacpp") && w.contains("sim")), "{:?}", cfg.warnings);
    assert!(!cfg.runnable("coder-24b") && cfg.runnable("reasoner-14b"));
}

#[tokio::test]
async fn a_model_with_a_missing_backend_is_never_routed_to() {
    let ws = tmp_repo();
    let mut raw: Value = serde_json::from_str(DEMO).unwrap();
    raw["models"][1]["backend"] = json!("gone");
    let e = Engine::new(Config::from_json(raw, None, Some(&ws)).unwrap(), true);
    assert_ne!(e.router.route("code").unwrap().model, "coder-24b");
    assert_eq!(e.state()["warnings"].as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_that_runs_out_of_turns_is_handed_on() {
    let ws = tmp_repo();
    // One turn per step is too few for the demo coder, so it gives up.
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto"}, "look": {"enabled": false}, "max_turns": 1, "default_style": "steps", "escalate": {"max": 1}})), true);
    let mut rx = e.bus.subscribe();
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    let mut notes = vec![];
    loop {
        match rx.try_recv() {
            Ok(ev) if ev["type"] == "note" => notes.push(ev["text"].as_str().unwrap_or("").to_string()),
            Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
    assert!(notes.iter().any(|n| n.contains("couldn't finish") && n.contains("Handing it to")), "{notes:?}");
    assert!(!run.tried.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_brief_first_and_a_review_by_another_model() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto"}, "look": {"enabled": false}, "default_style": "agent", "attempts": 1, "agent_brief": true, "review": {"enabled": true, "rounds": 1}})), true);
    let mut rx = e.bus.subscribe();
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    let (mut notes, mut routes) = (vec![], vec![]);
    loop {
        match rx.try_recv() {
            Ok(ev) if ev["type"] == "note" => notes.push(ev["text"].as_str().unwrap_or("").to_string()),
            Ok(ev) if ev["type"] == "route" => routes.push((ev["stepId"].as_str().unwrap_or("").to_string(), ev["model"].as_str().unwrap_or("").to_string())),
            Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
    assert!(notes.iter().any(|n| n.starts_with("Brief from")), "{notes:?}");
    let s1 = run.board.lock().unwrap().steps.iter().find(|s| s.id == "s1").map(|s| s.goal.clone()).unwrap_or_default();
    assert!(s1.contains("A brief from"), "{s1}");
    assert!(notes.iter().any(|n| n.contains("found 1 problem")), "{notes:?}");
    // The reviewer never reviews its own work.
    let coders: Vec<&String> = routes.iter().filter(|r| r.0.starts_with('s') || r.0.starts_with("review0") || r.0.starts_with("fix")).map(|r| &r.1).collect();
    let reviewer = routes.iter().find(|r| r.0 == "review").map(|r| r.1.clone()).expect("a review happened");
    assert!(!coders.contains(&&reviewer), "{routes:?}");
    assert_eq!(run.state(), "done", "{:?}", run.error.lock().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fix_that_worked_is_remembered_for_next_time() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto"}, "look": {"enabled": false}})), true);
    let run = e.start_run_at("add a greeting module", None, false).unwrap();
    wait_done(&run).await;
    assert_eq!(run.state(), "done");
    let dir = std::path::Path::new(&ws).join(".ocadox");
    let saved = std::fs::read_to_string(dir.join("fixes.jsonl")).unwrap_or_default();
    assert!(saved.contains("NOTES.md"), "the demo's failed check and its fix are kept: {saved}");
    let again = ocadox_core::failure::past_fixes(&dir, "error: pathspec 'docs/OTHER.md' did not match any file(s) known to git");
    assert!(again.contains("NOTES.md"), "{again}");
}
