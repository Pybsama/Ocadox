# Contributing to Lobe

Thanks for helping. A few things keep the project easy to work on.

## Ground rules

- **No frameworks in the UI.** It's vanilla HTML, CSS and JavaScript, loaded as plain scripts. No bundler, no npm step.
- **No runtime dependencies in the core.** `src/` uses only PHP's standard extensions (curl, json). Boson is the only Composer dependency, and only the desktop entry (`app.php`) uses it.
- **Nothing blocks the loop.** Anything that waits (HTTP, processes, sleeps) goes through `Loop` (`Loop::curl`, `Proc::run`, `Loop::sleep`, `Loop::await`) so the window stays responsive.
- **The core runs on PHP 8.3** so headless mode and CI work without Boson. The desktop app needs 8.4 because Boson does.
- **Plain words in the UI.** Name things by what people see ("Merge into project"), not by how they're built.

## Running things

```bash
php tests/run.php                  # full test suite, includes an end-to-end demo run
php bin/lobe serve --demo          # UI in your browser with simulated models
php app.php --demo --devtools      # desktop app with web inspector (needs composer install)
```

## Adding a backend

Implement `Lobe\Backends\BackendInterface` (`chat`, `load`, `unload`, `setAdapters`) and register its `kind` in `Engine::__construct`. Streaming must go through `Loop::curl` so it doesn't block.

## Adding a tool

Add a spec in `Agent\Tools::specs()` and a branch in `Tools::call()`. Keep descriptions to one line. Small models read them on every turn.

## Pull requests

- One change per PR, with a line in the description saying how you tested it.
- Add a test in `tests/run.php` for logic changes (routing, scheduling, repair, sandbox).
- Run `php tests/run.php` before pushing. CI runs it on PHP 8.3 and 8.4.
