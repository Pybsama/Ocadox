---
name: ocadox-dev
description: Use when changing Ocadox's own code. Recipes for the common changes - an engine call the app or CLI uses, a new agent tool, a config setting, a CLI command, a UI control - and where each goes.
---
# Changing Ocadox

Read `AGENTS.md` first. Find similar code before writing new code: most changes
copy a pattern that's already there. `grep` for a neighbour (for example
`"skills" =>` in `engine.rs`) and follow it.

## An engine call (used by the app and the CLI)

1. Put the logic in the feature's module in `crates/ocadox-core/src/` as a `pub fn` or `pub async fn` returning `anyhow::Result`.
2. In `engine.rs`, add the name to the `API` list, and an arm in `call()`:
   ```rust
   "myThing" => crate::my_module::my_thing(self, &s(0)),
   ```
   `s(i)` is argument i as a string; `args.get(i)` gives the raw JSON.
3. The app calls it with `await api('myThing', arg)` (or `tryApi`, which shows errors as a toast).

## A tool for agents

1. In `tools.rs`, add a `Def` to `BUILTIN`: name, a description that says when to use it, `params` (a JSON schema built with `obj(json!({...}), &["required"])`) and an `example`.
2. Add an arm in `call()`'s `match tool.as_str()` that returns `Ok(text)` or `Err(message)`.
3. If it only reads, consider adding it to `READ_ONLY` in `helpers.rs` so subagents can use it.
4. Test it in `tools.rs`'s test module, or through `ocadox_core::tools::call(&e, &run, &[], "name", &args, None)` in `tests/engine.rs`.

## A config setting

1. Add the field to `Config` (or the right `...Spec` struct) in `config.rs`, with a `///` comment saying what it does.
2. Add its default in the matching `impl Default`. Old config files must keep working, so every new field needs a default.
3. Read it with `engine.cfg.read().unwrap().my_field`.

## A CLI command

In `crates/ocadox-cli/src/main.rs`: add an arm to the big `match` (copy `"skills" =>`), and a line to the help text near the other commands. Flags come from `a.flags.get("name")`, positional arguments from `a.pos`.

## A control in the app

- Markup in `ui/index.html`, near related controls. Give it an `id` and a visible label.
- Behaviour in `ui/app.js`: listeners go with the others in the setup section (search `addEventListener('click'`); live updates from the engine arrive in the `switch (e.type)` that handles events.
- Styles at the end of `ui/app.css`, using the existing variables (`var(--bone)`, `var(--rule)`, `var(--hot-1)`, `var(--s2)`...).
- Check it: `node --check ui/app.js`.

## A test that runs a whole task

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn my_feature_works() {
    let ws = tmp_repo();
    let e = Engine::new(demo_cfg(&ws, json!({"sandbox": {"approval": "auto", "worktrees": true}, "look": {"enabled": false}, "checker": {"commands": []}})), true);
    e.start();
    let run = e.start_run_opts("add a greeting module", Default::default()).unwrap();
    wait_done(&run).await;
    assert_eq!(run.state(), "done");
}
```

Run just that test: `cargo test -p ocadox-core --test engine my_feature_works`.
