# Contributing to Ocadox

Thanks for helping. A few things keep the project easy to work on.

## Ground rules

- **No frameworks in the UI.** `ui/` is vanilla HTML, CSS and JavaScript, loaded as plain scripts. No bundler and no npm step. The same files run in the Tauri window and in browser mode.
- **The engine is a library.** `crates/ocadox-core` knows nothing about windows or HTTP. The desktop app and the CLI both drive it through `Engine::call(method, args)`, so a feature added there shows up everywhere.
- **Nothing blocks the runtime.** Waiting on models, processes or timers is async (tokio). Use `proc::run` for commands.
- **Plain words in the UI.** Name things by what people see ("Merge into project"), not by how they're built.

## Running things

```bash
cargo test                              # engine tests, including an end-to-end demo run
cargo run -p ocadox-cli -- serve --demo   # UI in your browser with simulated models
cargo run -p ocadox-app -- --demo         # desktop app (needs the Tauri system libraries)
cargo clippy --all-targets
```

## Adding a backend

Add a variant to `Backend` in `crates/ocadox-core/src/backends/mod.rs` with `chat` (streaming, calling `on_token`), `load`, `unload` and `set_adapters`, and pick it by `kind` in `Backend::new`.

## Adding a tool

Add it to `BUILTIN` in `crates/ocadox-core/src/tools.rs` and handle it in `tools::call`. Keep the description to one line: small models read it on every turn.

## Pull requests

- One change per PR, with a line saying how you tested it.
- Add a test in `crates/ocadox-core/tests/engine.rs` (or a unit test) for logic changes: routing, scheduling, repair, sandbox.
- `cargo test` and `cargo clippy` should pass. CI runs both, and builds the desktop app.
