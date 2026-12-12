# Lobe

Lobe is an agentic development environment for **local models**. You give it a task. A small "brain" model splits the task into steps, and each step goes to whichever of your local models is best at that kind of work: a coder for edits, a reasoner for debugging, a vision model for screenshots, a small fast model for docs. A VRAM-aware scheduler swaps models in and out so it all runs on one GPU, and a governor keeps your hardware inside the limits you set.

It is a desktop app built with [Boson PHP](https://bosonphp.com) and a plain HTML, CSS and JavaScript interface. No frameworks and no build step. It can also run headless in your browser or terminal.

![A run in progress: the reasoner lobe is working, the coder is unloaded, and a command waits for approval](docs/screenshot-run.png)

## What it does

- **Brain and lobes.** The planner breaks a task into steps tagged `code`, `reason`, `vision` or `fast`. The router sends each step to the best model and records why, so you can always see the reasoning and the runners-up.
- **Three routing modes.**
  - *Rules*: a fixed skill-to-model table.
  - *Scores*: the best skill score that fits in VRAM, preferring models already loaded.
  - *Learned*: like scores, but adjusted by how often each model's work actually passed your checks.

  Pins ("always use X for code") override all three.
- **VRAM scheduling.**
  - A "will it fit?" estimator covers weights, KV cache at your context length, and overhead.
  - Models marked `resident` stay loaded.
  - Everything else loads on demand, and the least recently used model is unloaded first.
  - Ready steps run in an order that minimizes swaps.
  - LoRA adapters on llama-server are switched in milliseconds instead of reloading the model.
- **Hardware governor.**
  - VRAM budget.
  - GPU power cap (`nvidia-smi -pl`).
  - Pause above a GPU temperature.
  - Pause while chosen programs run (games, renders).
  - Manual pause.
  - Concurrency limit.
  - CPU and RAM caps for agent commands, through a systemd user scope (cgroups v2).
- **Made for small models.**
  - Tool calls use one simple JSON shape.
  - Output is constrained to a JSON schema where the backend supports it.
  - A repair layer fixes what small models get wrong: prose around the JSON, code fences, single quotes, trailing commas, Python `True`/`None`, `<think>` blocks, OpenAI-style function objects, and near-miss tool names. Anything it can't fix goes back to the model as a short, specific error.
- **Context management.**
  - A repo map lists files and their classes and functions, with no native dependencies.
  - A shared task board means each model only sees what its step needs.
  - The fast model compacts the context automatically at 70% of the window.
- **Safe by default.**
  - Each run works in its own git worktree and branch, and every step is a checkpoint you can undo.
  - Commands go through approval (ask, allowlist or auto).
  - Commands run in bubblewrap or Docker with the network off.
  - Nothing touches your checkout until you press *Merge*, which stages the changes without committing them.
- **Checker loop.** Your test and lint commands run after each attempt. When they fail, the error goes back to the brain, which plans a fix.
- **MCP tools.** Add any stdio MCP server, and its tools show up to the agents.
- **LocalBench import.** Turn benchmark results into skill scores, so routing uses measured numbers instead of guesses.
- **Private.** No telemetry, no cloud calls. The browser mode listens on 127.0.0.1 only, behind a session token.

## Try it in two minutes (no GPU needed)

Demo mode simulates an RTX 3090 and five scripted models. It walks every path a real run takes: planning, routing, swapping, a sloppy tool call that gets repaired, a command approval, a failed check, the fix, and the merge.

```bash
git clone https://github.com/kennethyork/Lobe.git && cd Lobe
cd /some/git/project              # Lobe works on the repo you run it from
php /path/to/lobe/bin/lobe serve --demo
# open the link it prints, type a task, press Start run
```

Or in the terminal only:

```bash
php /path/to/lobe/bin/lobe run "add a greeting module" --demo
```

Headless mode needs PHP 8.3+ with curl and git. It runs without Composer.

## Desktop app

The desktop app needs PHP 8.4+ with the FFI extension (a Boson requirement).

```bash
cd lobe
composer install
php app.php --demo                       # try it
php app.php --workspace=/path/to/repo    # real use, with lobe.config.json in the repo or ~/.config/lobe/
composer compile                         # optional: build a standalone binary with Boson's compiler
```

## Set up your models

```bash
cd your-project
php /path/to/lobe/bin/lobe init     # writes lobe.config.json
php /path/to/lobe/bin/lobe models   # VRAM estimate per model, and whether it fits
php /path/to/lobe/bin/lobe fit coder --ctx=32768
php /path/to/lobe/bin/lobe route    # where each kind of step would go right now
```

Backends (anything OpenAI-compatible works):

| `kind` | Use it for | Loading and unloading |
|---|---|---|
| `ollama` | Ollama | `keep_alive` load and unload |
| `llama-swap` | several llama-servers behind [llama-swap](https://github.com/mostlygeek/llama-swap) | loads on first request, `/unload` frees |
| `llamacpp` | a single llama-server | fixed model, LoRA adapters via `/lora-adapters` |
| `openai` | vLLM, LM Studio, anything else | no-op; the server manages memory |

Each model entry tells Lobe what the model is good at (`skills`, 0–100) and how big it is (`file_gb` or `params_b` + `quant_bits`, plus `ctx` and optionally `kv_bits`). Add `layers`, `kv_heads` and `head_dim` for an exact KV-cache estimate. See [`config/lobe.config.example.json`](config/lobe.config.example.json), which is sized for a 24 GB card.

### Skill scores from LocalBench

```bash
lobe bench import results.json   # or .csv: model,category,score[,tok_s]
```

Categories map to skills (`humaneval`, `mbpp` and `coding` → code; `math` and `reasoning` → reason; `tool_use` and `agentic` → plan; and so on). Scores from 0–1 are scaled to 0–100. The result is saved to `.lobe/scores.json` and overrides the config. If your export uses other field names, edit `FIELD_ALIASES` in `src/Bench/LocalBench.php`.

## How a run works

1. **Plan.** The planning lobe reads the task and the repo map, and returns up to 8 steps with kinds, files and dependencies.
2. **Route.** Each ready step is routed. Steps whose model is already in VRAM go first.
3. **Work.** The lobe loops on tool calls (`list_files`, `read_file`, `search`, `edit_file`, `write_file`, `run_command`, `note`, `finish`, plus MCP tools) until it finishes the step. Each finished step is a git checkpoint.
4. **Check.** Your checker commands run. On failure, the brain plans a fix with the error in hand, up to `max_retries` times.
5. **Learn.** Pass and fail are recorded per model per kind of step. A failure is blamed on the steps whose files the error mentions, or on the planner if it mentions none.
6. **Review.** Open *Review changes* to see the diff, then merge, undo the last step, or discard the run.

## Layout

```
app.php                  Boson desktop entry: window, lobe:// scheme, JS bridge
bin/lobe                 CLI: init, models, fit, route, bench, run, serve
src/Loop.php             Fiber scheduler: non-blocking HTTP, processes, timers
src/Engine.php           Wiring + the API the UI calls
src/Brain/Orchestrator   Plan → route → work → check → fix
src/Agent/               Specialist loop, tools, shared task board
src/Router.php           Rules, scores, learned routing; pins
src/Scheduler.php        VRAM residency, LRU eviction, LoRA adapters
src/Hw/                  Monitor (nvidia-smi, /proc), Governor, VRAM estimator
src/Sandbox.php          Worktrees, checkpoints, approvals, bwrap/Docker
src/Repair.php           Tool-call repair for small models
src/Context/             Repo map, context budget and compaction
src/Mcp/                 Minimal stdio MCP client
src/Backends/            OpenAI-compatible backend, demo backend
src/Web/Server.php       Browser mode: HTTP + server-sent events
ui/                      Vanilla HTML, CSS, JS (scan.js draws the brain)
tests/run.php            Test suite, no PHPUnit needed
```

## Roadmap

- tree-sitter repo map and local embeddings search
- Per-hunk accept and reject in the diff view
- Parallel steps when two lobes fit in VRAM at once
- AMD GPUs (rocm-smi) in the monitor
- Fill-in-the-middle autocomplete in an editor pane
- One-click LocalBench runs against the current model set

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Bug reports are most useful with your GPU, backend, models and quants.

## License

Apache-2.0. The bundled Schibsted Grotesk font is under the SIL Open Font License (`ui/fonts/OFL-LICENSE.txt`).
