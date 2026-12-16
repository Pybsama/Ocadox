# Working on Lobe

Lobe is a coding agent app for local models: a Rust engine, a Tauri v2 desktop
app, a `lobe` command, and a plain HTML/CSS/JS interface. These notes are for
any agent (Lobe itself included) changing this repository.

## Layout

- `crates/lobe-core/src/`: the engine. Everything real happens here.
  - `engine.rs`: the `Engine`, its `API` list and `call()` (every app and CLI action), runs, `RunOpts`
  - `orchestrator.rs`: how a run goes (agent mode, plan mode, checks, fixes)
  - `specialist.rs`: the agent loop (tool calls, check before finishing)
  - `tools.rs`: the tools agents get (`read`, `edit`, `write`, `shell`, `glob`, `grep`, ...)
  - `config.rs`: `lobe.config.json`, with defaults in `impl Default for Config`
  - `backends/`: Ollama and OpenAI-style model servers, plus `mock.rs`, the demo's scripted models
  - one file per feature otherwise (`agents.rs`, `skills.rs`, `benchmark.rs`, `pack.rs`, ...), each starting with a `//!` comment saying what it is
- `crates/lobe-core/tests/`: integration tests. `engine.rs` has the helpers `tmp_repo()`, `demo_cfg(ws, patch)` and `wait_done(&run)`.
- `crates/lobe-cli/src/main.rs`: the `lobe` command. Each subcommand is an arm of the big `match`; the help text is in the same file.
- `src-tauri/`: the desktop app shell. It just forwards `lobe_call` to `Engine::call`.
- `ui/`: the interface: `index.html`, `app.js`, `app.css`, `bridge.js`. No framework, no build step.
- `editors/vscode/`: the VS Code extension (plain JavaScript, no build step).

## Rules

- **Local models only.** Never add a call to a cloud AI service. Model servers must pass `net::is_local`.
- **Plain HTML, CSS and JavaScript** in `ui/` and `editors/`. No frameworks, bundlers or npm packages. The one exception is xterm.js (MIT), copied into `ui/vendor/xterm/` (never from a CDN) for the terminal tabs, and loaded only when a terminal opens.
- **Words people see are plain and specific**: sentence case, say what happens ("Save agent", not "Submit"), errors say what to do next.
- **Keep the build clean**: `cargo clippy --all-targets -- -D warnings` must pass. No `unwrap()` on anything a user can cause; return an `anyhow` error with a plain message.
- **Every new behaviour gets a test**, in the module's `#[cfg(test)] mod tests` or in `crates/lobe-core/tests/`. Demo models (`demo_cfg`) let a test run a whole task without a GPU.
- **Don't edit** `Cargo.lock` by hand, `src-tauri/gen/`, or anything under `target/`.
- New engine features usually touch four places: the module, `Engine::call` (and the `API` list), the CLI, and the UI. See the `lobe-dev` skill.

## Checking your work

Quick (use while working):

```
cargo check -p lobe-core
cargo test -p lobe-core --lib
```

Before finishing a change to the engine, also:

```
cargo clippy -p lobe-core -p lobe-cli --all-targets -- -D warnings
cargo test -p lobe-core --test engine <name of the test you added>
```

The whole suite (`cargo test -p lobe-core -p lobe-cli`) takes several minutes; CI runs it on every push.
