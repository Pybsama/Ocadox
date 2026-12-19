# Ocadox

Ocadox is an agentic development environment for **local models**. You give it a task. A small "brain" model splits the task into steps, and each step goes to whichever of your local models is best at that kind of work: a coder for edits, a reasoner for debugging, a vision model for screenshots, a small fast model for docs. A VRAM-aware scheduler swaps models in and out so it all runs on one GPU, and a governor keeps your hardware inside the limits you set.

It runs on Nvidia cards (Windows and Linux), Apple Silicon Macs (unified memory) and AMD cards on Linux, or on the CPU with smaller models.

It is a Rust engine with a [Tauri](https://tauri.app) desktop app and a plain HTML, CSS and JavaScript interface (no frontend framework, no bundler). The same engine also runs headless in your browser or terminal through the `ocadox` command.

![A run in progress: the reasoner lobe is working, the coder is unloaded, and a command waits for approval](notes/screenshot-run.png)

## What it does

- **Brain and lobes.** The planner breaks a task into steps tagged `code`, `reason`, `vision` or `fast`. The router sends each step to the best model and records why, so you can always see the reasoning and the runners-up.
- **Three routing modes.**
  - *Rules*: a fixed skill-to-model table.
  - *Scores*: the best skill score that fits in VRAM, preferring models already loaded.
  - *Learned* (the default): like scores, but corrected by how often each model's work actually passed your checks and the frontier benchmark's hidden tests. The preset's scores are estimates on their own scale, so they're calibrated against your real results first: a model you've measured isn't put behind one you haven't.

  Pins ("always use X for code") override all three.
- **VRAM scheduling.**
  - A "will it fit?" estimator covers weights, KV cache at your context length, and overhead.
  - Models marked `resident` stay loaded.
  - Everything else loads on demand, and the least recently used model is unloaded first.
  - Ready steps run in an order that minimizes swaps.
  - LoRA adapters on llama-server are switched in milliseconds instead of reloading the model.
- **Hardware governor.**
  - VRAM budget.
  - GPU power cap (`nvidia-smi -pl` on NVIDIA cards; setting it to 0 puts the card back to its default). Macs have no NVIDIA GPU, so there a cap turns on Low Power Mode and 0 turns it off. It needs an administrator on Windows and root on Linux and macOS, so `ocadox setup` (and the setup in the app) offers to allow it once; `ocadox setup power` or Limits > *Allow Ocadox to set it* does it later. On Windows that's a scheduled task, "Ocadox GPU power cap", that runs as administrator and only ever runs `nvidia-smi -pl` with a number; on Linux and macOS it's a small root-owned helper (`/usr/local/sbin/ocadox-gpu-power`, which only takes a wattage, or on/off for Low Power Mode) and a sudoers rule for just that helper. Ocadox itself doesn't run as administrator.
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
  - A repo map built with tree-sitter (Rust, Python, JavaScript, TypeScript, Go, Java, PHP, C, C++; other languages by pattern), ranked like Aider's so the files that matter for this task come first.
  - Models can look up where anything is defined and used, and search code by what it does.
  - A shared task board means each model only sees what its step needs.
  - The fast model compacts the context automatically at 70% of the window.
- **Safe by default.**
  - Each run works in its own git worktree and branch, and every step is a checkpoint you can undo.
  - Commands go through approval (ask, allowlist or auto).
  - Commands run in bubblewrap or Docker with the network off.
  - Nothing touches your checkout until you press *Merge*, which stages the changes without committing them.
- **It looks at what it builds.** After a step that changes UI files (HTML, CSS, JSX, Vue, Svelte, PHP templates), Ocadox opens the page in a hidden Chrome or Edge, takes a screenshot and shows it to the best vision model, along with the step's goal and any mockup images in the plan. Problems it sees go back to the coder that built the page, for up to two rounds. Every screenshot and finding shows up under its step; click one to see it full size.
- **Checker loop.** Your test and lint commands run after each attempt. When they fail, the error goes back to the brain, which plans a fix.
- **MCP tools.** Add any stdio MCP server, and its tools show up to the agents.
- **LocalBench import.** Turn benchmark results into skill scores, so routing uses measured numbers instead of guesses.
- **Local models only.** Ocadox never sends your code to a cloud model. A model server has to be on this computer or your own network (another PC, a home server, a machine on your Tailscale); a backend pointing at a cloud API is refused when the config loads and on every request.
- **Private, and you can prove it.** No telemetry, no cloud calls. Offline mode blocks anything that would leave your network and shows a report of every connection Ocadox made. The browser mode listens on 127.0.0.1 only, behind a session token, unless you turn on phone access.

## Install

Download the app for Windows, macOS or Linux from [Releases](https://github.com/kennethyork/Ocadox/releases/latest). It updates itself. For the `ocadox` command alone:

```bash
curl -fsSL https://raw.githubusercontent.com/kennethyork/Ocadox/main/install.sh | sh      # macOS, Linux
```

```powershell
irm https://raw.githubusercontent.com/kennethyork/Ocadox/main/install.ps1 | iex           # Windows
```

Both check the download's checksum before installing, and use the nightly build until there's a release (`OCADOX_VERSION=nightly` asks for it outright). Then run `ocadox setup` in a project, and `ocadox chat` for the full-screen terminal app.

## Try it in two minutes (no GPU needed)

Demo mode simulates an RTX 3090 and five scripted models. It walks every path a real run takes: planning, routing, swapping, a sloppy tool call that gets repaired, a command approval, a failed check, the fix, and the merge.

```bash
git clone https://github.com/kennethyork/Ocadox.git && cd Ocadox
cargo build --release -p ocadox-cli          # builds the `ocadox` command
cd /some/git/project                        # Ocadox works on the repo you run it from
/path/to/Ocadox/target/release/ocadox serve --demo
# open the link it prints, type a task, press Start run
```

Or in the terminal only:

```bash
ocadox run "add a greeting module" --demo
```

## Desktop app (Tauri)

### Windows

Install once: [Rust](https://rustup.rs) (the default MSVC toolchain), the [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with "Desktop development with C++", and [Git for Windows](https://git-scm.com/download/win). WebView2 is already part of Windows 10 and 11. Then, in PowerShell:

```powershell
git clone https://github.com/kennethyork/Ocadox.git
cd Ocadox
cargo run -p ocadox-app -- --demo
```

On Windows, agent commands run in Git Bash if it's installed, otherwise in PowerShell. The bubblewrap sandbox and the CPU/RAM caps for commands are Linux-only; use `"mode": "docker"` (Docker Desktop) for isolation on Windows.

### macOS

Install [Rust](https://rustup.rs) and the Xcode command line tools (`xcode-select --install`), then `cargo run -p ocadox-app -- --demo`. On Apple Silicon, Ocadox counts the share of unified memory macOS lets the GPU use (about two thirds of RAM, three quarters above 36 GB, or `iogpu.wired_limit_mb` if you raised it). Agent commands run in macOS's own sandbox (`"mode": "seatbelt"`, set by `ocadox setup`): they can write only inside the run's folder, and with the network off they can reach only your Mac. GPU temperature and power need root on macOS, so those limits don't apply there.

### Linux

On Debian or Ubuntu, install Tauri's system libraries once:

```bash
sudo apt install libwebkit2gtk-4.1-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev librsvg2-dev build-essential
```

Then:

```bash
cargo run -p ocadox-app -- --demo                          # try it
cargo run -p ocadox-app -- --workspace=/path/to/repo       # real use, with ocadox.config.json in the repo or ~/.config/ocadox/
cargo install tauri-cli --version "^2"; cargo tauri build   # installers in target/release/bundle/ (.deb/AppImage on Linux, .msi/.exe on Windows)
```

**Changing the project folder.** Click the folder name at the top left of the app to open another project: paste a path, or look through your folders and recent projects. The desktop app restarts in the folder you open and starts there again next time (recent folders are kept in `~/.config/ocadox/recent-folders.json`). In browser mode, the picker shows the command to start Ocadox in that folder.

## A big model lineup for a 24 GB card

```bash
ocadox init --preset=3090    # 18 Ollama models plus LM Studio, llama-swap and vLLM examples
ocadox models                # which are downloaded, missing, or on a backend that isn't running
ocadox pull                  # download the missing Ollama models (about 200 GB for all; --only=a,b for some)
```

| Kind of work | Models in the lineup |
|---|---|
| Code | qwen3.6:27b-coding, qwen3-coder:30b, glm-4.7-flash, devstral-small-2:24b, codestral:22b, qwen3:14b |
| Reason | gpt-oss:20b, magistral:24b, deepseek-r1:14b, phi4:14b |
| Plan and all-round | gemma4:26b, qwen3.5:9b |
| Vision | qwen3-vl:8b, gemma4:12b, mistral-small3.2:24b |
| Fast | lfm3:1.7b (always loaded), granite4.2:3b, gemma4:e4b |

The skill scores in the preset are starting guesses from public rankings, not measurements. Ocadox corrects them as it goes: every run whose checks pass or fail, and every exercise of the frontier benchmark, goes into each model's record. The Models page shows the score Ocadox actually routes by, dimmed while it's still an estimate. Running the benchmark once with each coding model (`ocadox benchmark polyglot --model=<id> --limit=30`) is the fastest way to replace the guesses with measurements. You can also run LocalBench and `ocadox bench import` the results.

Ocadox checks every backend every 30 seconds. Routing only picks models that are downloaded and whose backend is running; pins and rules fall back to the next best model when theirs isn't available. Turn a model off or on from its card, or with `"enabled": false` in the config.

## Set up your models

The quickest way is the setup wizard. It finds your GPU and any running model servers (Ollama, llama-swap, llama-server, LM Studio), picks a lineup that fits your VRAM and covers every kind of work, downloads what's missing through Ollama, writes `ocadox.config.json` and checks each model. The app opens it on first start; in a terminal:

```bash
cd your-project
ocadox setup                    # or --yes to accept the suggested lineup
```

To set things up by hand:

```bash
cd your-project
ocadox init                     # writes ocadox.config.json (or --preset=3090 for the big lineup)
ocadox models                   # VRAM estimate per model, and whether it fits
ocadox fit coder --ctx=32768
ocadox route                    # where each kind of step would go right now
```

Backends (anything OpenAI-compatible works):

| `kind` | Use it for | Loading and unloading |
|---|---|---|
| `ollama` | Ollama | `keep_alive` load and unload |
| `llama-swap` | several llama-servers behind [llama-swap](https://github.com/mostlygeek/llama-swap) | loads on first request, `/unload` frees |
| `llamacpp` | a single llama-server | fixed model, LoRA adapters via `/lora-adapters` |
| `openai` | vLLM, LM Studio, anything else | no-op; the server manages memory |

Each model entry tells Ocadox what the model is good at (`skills`, 0–100) and how big it is (`file_gb` or `params_b` + `quant_bits`, plus `ctx` and optionally `kv_bits`). Add `layers`, `kv_heads` and `head_dim` for an exact KV-cache estimate. See [`config/ocadox.config.example.json`](config/ocadox.config.example.json), which is sized for a 24 GB card.

### Skill scores from LocalBench

```bash
ocadox bench import results.json   # or .csv: model,category,score[,tok_s]
```

Categories map to skills (`humaneval`, `mbpp` and `coding` → code; `math` and `reasoning` → reason; `tool_use` and `agentic` → plan; and so on). Scores from 0–1 are scaled to 0–100. The result is saved to `.ocadox/scores.json` and overrides the config. If your export uses other field names, edit `FIELD_ALIASES` in `crates/ocadox-core/src/localbench.rs`.

### Visual checks

On by default whenever a vision model is available and Chrome, Chromium or Edge is installed. In `ocadox.config.json`:

```json
"look": { "enabled": true, "url": null, "max_rounds": 2, "mobile": false }
```

- `url`: open this instead of the step's HTML file, for apps served by a dev server (for example `http://localhost:5173`).
- `mobile`: also review a phone-width screenshot.
- `browser`: path to the browser, if it isn't found automatically.

To build from a mockup, put the image in your project and name it in the task ("build this page from design/home.png"). The reviewer compares every screenshot against it.

### Design brief

Put your colors, fonts, spacing and layout rules in `DESIGN.md` at the project root (committed and shared) or `.ocadox/design.md` (just yours). You can also write it in **Improve → Design brief**, which has an example to start from. Add up to three screenshots of pages whose look you want as style references; they're stored in `.ocadox/design/`.

Every UI step gets the brief in its instructions. Every visual review and visual tournament is judged against the brief and the references, and gives the page a 0–100 score.

### Autonomous runs

`sandbox.approval` decides when Ocadox stops to ask: `"ask"` (every command not on the allowlist), `"allowlist"` (only unknown commands), or `"auto"` (never). `ocadox run --yes` does the same for one run. Pair `"auto"` with `"mode": "bwrap"` or `"docker"` so agents can't touch anything outside the project.

## Working with Ocadox

### Agent or Plan

Build tasks run one of two ways. Pick in the task box, with `ocadox run --plan`, or with `"default_style"` in the config.

- **Agent** (the default): no plan up front. Your best coding model takes the whole task and works in a loop: reading, editing, running your tests and fixing what fails, until the tests pass. When it needs help it hands a question to another of your models with the `subagent` tool: the reasoner to think a problem through, the vision model to look at a screenshot or the page it built, the fast model for quick writing. A subagent can read and search the project itself before it answers. While it works, the agent's model is let go, so the two never need to fit in VRAM together.
- **Plan**: the brain plans up to eight steps first and gives each one to the model best at that kind of work. Use it for big jobs that split cleanly, or to check the plan before anything changes.

Either way, a coding step can't just say it's done. When it calls finish, Ocadox runs your checks, and if they fail the step gets the error back and keeps going (up to three times; in Plan mode this happens on the last coding step). Agents may run your check commands and read-only commands (`git status`, `git diff`, `ls`, `cat`, `grep`, `find` without `-exec` or `-delete`, and so on) without asking, even in unattended runs. Anything else still asks you, or is refused when nobody's watching.

### Images and video

Agents can make images and short videos during tasks (sprites, textures, icons, backgrounds, marketing art, trailers) and look at images and videos you give them, such as a mockup or a screen recording of a bug. Everything runs on your computer. Ocadox downloads [stable-diffusion.cpp](https://github.com/leejet/stable-diffusion.cpp) and the models once, into `~/.ocadox/media`, and unloads the language models while it generates, since the two don't share a GPU.

| Setting | Model | Download | Good for |
|---|---|---|---|
| Fast images | Flux.1 schnell (8-bit) | about 18 GB | Assets while agents work: seconds per image |
| Quality images | Qwen-Image (6-bit) | about 25 GB | Marketing: better detail and text in the picture |
| Fast video | Wan 2.1 1.3B | about 9 GB | Short 480p clips, placeholders |
| Quality video | Wan 2.2 5B | about 17 GB | 720p clips; several minutes each |

All of them are Apache 2.0, so what you make can be used commercially. Set them up in Improve > Images and video, or with `ocadox media setup fast-image,fast-video` (or `all`). Agents get three tools: `make_image` and `make_video` (saved into the project, inside the task's folder if it has one) and `see`, which needs a vision model and, for videos, ffmpeg. You can also make one yourself: `ocadox media image "launch poster for my game, bold title text" poster.png --quality`. Videos are saved as `.webm`, `.webp` or `.avi`, not `.mp4`.

## Writing

Ocadox writes as well as codes: lore, stories, dialogue, quest text, store pages, marketing copy. A task that's writing (like "Write lore for the five factions in docs/lore.md") goes to your best writing model, not your best coder. In the 3090 preset that's Gemma 4 26B, then Mistral Small. Your tests aren't run over it. Writing into a data file, like dialogue in JSON, counts as code, so the format stays valid. The built-in `creative-writing` skill keeps agents in your voice: give a project a `WRITING.md` (the voice in three words, names and their spellings, words to avoid, two short examples) and agents follow it. The writing scores are estimates, like the others, and real results correct them.

## Books

`ocadox book new "The Glass Orchard" --premise="..."` makes a book folder:
- `WRITING.md` for the voice
- `outline.md` with one `## Chapter N: Title` section per chapter
- `characters.md`
- `summaries.md`
- `chapters/`

A book is too long for a local model to hold at once, so it's written one chapter per task. In the book folder, `ocadox book next` writes the next chapter from the outline. It reads the voice, the characters, every earlier chapter's summary and the end of the last chapter, then adds its own summary for the chapters after it. `ocadox book` shows which chapters are written, and `ocadox book export` puts them together as `book/book.md` and `book.html`, plus `book.epub` if pandoc is installed. In the app, "write the next chapter" works the same way through the built-in `book-writing` skill. Chapters go to your best writing model. Expect drafts to edit, not finished pages. If you publish, stores like Amazon KDP ask whether a book contains AI-generated text.

## Your own art engine (no AI)

If you make art with Kenneth York's Art, point Ocadox at it (Improve > Images and video, or `"art": {"app": "path/to/index.php"}`). Agents can then use it with three tools, and nothing is AI:

- `paint` makes a painting from a seed and style (`mine` is the signature style, or a subject like `landscape`), or repaints a project image such as a game screenshot in a photo style (`mine`, `oil`, `watercolour`, `kintsugi`...). The same seed and style always paint the same picture.
- `paint_video` records a process video of a painting being made: vertical, square, 4:5 or 16:9, saved as MP4. It plays in real time.
- `promo` makes a finished promotional piece. The painting fills the frame (with no print border), and a headline, subtitle, button line and logo are laid out for where it'll go: YouTube thumbnail, square post, 4:5 feed, 9:16 story, 3:1 banner or 2:3 poster.

Ocadox reads the painting page out of your app and runs it in its headless browser on your computer. Nothing of the app is copied into Ocadox, and nothing is sent to your server. From the terminal: `ocadox media paint out.png --style=mine --seed=314`, `ocadox media paint-video out.mp4 --seconds=70 --shape=vt`, `ocadox media promo thumb.png --kind=thumbnail --title="Block Worlds is out" --cta="Play free" --photo=screenshot.png`.

## Ready-made connections

Connect apps in Improve > Connections or with `ocadox connect`:

- **github**: issues, pull requests, repos, releases and Actions runs, through GitHub's own MCP server (in Docker, or the `github-mcp-server` program). `ocadox connect add github --token=<personal access token>`
- **browser**: a real headless browser (Microsoft's Playwright MCP) to play-test web games and check sites. Needs Node.js.
- **blender**: build and change 3D scenes and assets in Blender (the community mcp-for-blender server; install its Blender add-on and click Start MCP Server). Needs uv, which Ocadox downloads when you set up audio.
- **folders**: read and write folders outside the project, like your art or music folders. `ocadox connect add folders --folders="D:\Art;D:\Music"`
- **notion**: your Notion pages and databases. Notion no longer maintains this local server, but it works.

Each one runs on your computer and talks to the app directly; your models stay local. Tokens go in `~/.ocadox/secrets.json`, not in `ocadox.config.json`, which may end up in a repo.

Connections are kept small for local models. A connection's tools are offered only when a task is about it (its words, like "issue" or "pull request" for GitHub, or `#github` anywhere in the task), and a connection with many tools offers only the ones that fit the task best (GitHub: 18 of its tools). Your own MCP servers can do the same with `"when": [...]` and `"max_tools": N` in their config entry.

**Any server from the MCP Registry.** `ocadox connect search slack` (or Search the registry in the app) looks through the official MCP Registry and shows how each server would run here: with npx, uv or Docker on your computer, or hosted. `ocadox connect install <name>` sets it up, asking for any keys it needs, and keeps it small for your models in the same way (its tools only when a task is about it, at most 15).

**Hosted servers.** Some apps only offer their MCP server online (GitHub's, Linear's, Stripe's). Ocadox can use those too, over Streamable HTTP with a token: install them from the registry, or `ocadox connect url <name> <address> --token=<token>`. The app's data goes to that service, but the AI stays on your computer, and offline mode turns hosted servers off. With no token, Ocadox signs in the way the MCP spec describes: it finds the service's sign-in from the server's metadata, registers itself, opens your browser to sign in (OAuth with PKCE), and catches the answer on a private local port. The tokens go in `~/.ocadox/secrets.json` and are renewed when they run out; if a sign-in can't be renewed, `ocadox connect login <name>` (or Sign in again in the app) does it again. A service that doesn't let apps register themselves needs a token instead.

There's no ready-made Gmail or Discord connection: neither has a maintained local MCP server.

### Ocadox as an MCP server

Other apps can hand work to Ocadox: VS Code's own agent, Claude Desktop, Cursor or another agent. `ocadox mcp setup` prints the entry to add. It gives them `ocadox_task` (do something, slash commands like `/image` included), `ocadox_ask`, `ocadox_status`, `ocadox_diff`, `ocadox_merge`, `ocadox_discard` and `ocadox_worker`. Tasks run on your local models with the brain choosing as usual, and their changes wait in a copy until `ocadox_merge`. If the Ocadox app or `ocadox serve` is open on the project, `ocadox mcp` hands everything to it, so there's one Ocadox and one schedule for your GPU; otherwise it runs Ocadox itself.

The desktop app now listens on a private local port (in `.ocadox/serve.json`), so the VS Code extension and `ocadox mcp` work with the app open, without `ocadox serve`.


## The terminal app

`ocadox chat` opens a full-screen terminal app, like Claude Code's or OpenCode's. The conversation scrolls above and you type below. A bar at the top shows which models are loaded on your GPU and what the brain is doing now. Each step shows which of your models took it and why, along with tool calls, checks and answers as they happen.

- **Tab** switches between Ask (answers, changes nothing) and Do. In Do, each message continues the last task until you `/merge` or `/discard` it.
- **/** lists commands: the making ones (`/image`, `/music`, ...), your own, and the app's: `/diff`, `/merge`, `/discard`, `/new`, `/stop`, `/brain` (which model the brain picks for each kind of work, and why), `/keep` (keep the best set loaded) and `/quit`.
- **@** adds a file, or a worker (`@ada add a pause menu`).
- **y / n / a** answers a command that needs approval; when a plan is ready, Enter starts it or you type what to change.
- **Esc** stops a running task, and typing while it runs tells it something. PgUp/PgDn scroll, Up/Down bring back earlier messages, Alt+Enter or Ctrl+J adds a line, Ctrl+C quits.

It borrows OpenCode's keys, so they'll feel familiar, and it all runs on your own models:

- **Ctrl+P** lists everything you can do. **Ctrl+X** is the leader key: then **m** picks a model for the session (or the brain, the default), **a** an agent or worker (also Shift+Tab), **l** an earlier task to continue, **n** a new task, **u** undo the last step, **r** redo it, **e** writes the message in your editor (`VISUAL` or `EDITOR`), **y** copies the last answer, **b** shows or hides the panel, **Enter** queues the message to run after the current task, and **q** quits.
- **F2** and **Shift+F2** switch between the models you've picked this session (and the brain).
- **!** at the start runs a shell command in the project, with its output in the conversation. **@path#20-45** sends those lines along. **/btw** asks a side question without touching the task.

**The brain panel** on the right (Ctrl+B) shows, live: which model the brain picks for each kind of work and its score (or that you pinned one), what's loaded with a VRAM bar, the governor's limits and whether it has paused work and why, and every model's state. A second bar at the top shows the GPU's load, VRAM, temperature and power, CPU and RAM. From the chat: `/governor`, `/limit temp 80` (or vram, power, cpu, ram, runs; `off` clears), `/pause` and `/resume`, `/routing learned`, `/pin code qwen-27b`, `/models`, `/keep` and `/offline on`. When the governor pauses work (a game starts, the GPU runs hot), the conversation says so and why.

`ocadox chat --plain` (or piping it) gives the old line-by-line chat.

**On your desktop.** `ocadox shortcut` (in a project folder, or `--folder=D:\Games\Block-Worlds`) puts a shortcut on your desktop that opens the terminal app on that project: in Windows Terminal if you have it, a Terminal window on macOS, or your terminal on Linux. The desktop app can do the same: Limits > Terminal app has **Open in a terminal** and **Add a desktop shortcut** for the open project, and the tray icon has **Open Ocadox in a terminal**. They need the `ocadox` command installed.

## Builds and releases

- **Every push** runs CI on Linux, Windows and macOS: the engine tests and clippy, the desktop app built and then opened with the demo models to answer a question and finish a task through its local port (`scripts/app-smoke.py`), the `ocadox` command's demo run, the VS Code extension packaged, and a check that the version matches everywhere.
- **Nightly:** when CI passes on main, the app is built for all three systems, each build is opened and runs a demo task, and the installers and the VS Code extension (`ocadox-vscode.vsix`) replace the last ones in the `nightly` pre-release on GitHub. That's the newest working build, without building it yourself.
- **Releases, on their own:** `scripts/bump.sh 0.4.0 --push` sets the version everywhere (Cargo, the desktop and phone apps, the VS Code extension), commits and pushes to main. When CI passes on that commit, the Release workflow tags `v0.4.0`, builds the installers, the `ocadox` command for each system, the extension and the phone app, opens each desktop build and runs a demo task in it, and publishes the release with notes made from the commits since the last one. It's only published once every part is up; pushes that don't change the version just update the nightly. Signing and self-updating installed apps need the keys listed at the top of `.github/workflows/release.yml`; without them the builds are unsigned and don't update themselves.

## The corner chat

The desktop app puts a small Ocadox bubble in the bottom-right corner of your screen, over your other windows. Click it to ask about the open project, or switch to Do and tell Ocadox what to change: it works quietly in its own copy, shows which of your models the brain picked for each part, and ends with Merge, Drop it or See the changes. Each new message in Do continues the last job until you merge or drop it, and `@ada ...` gives the job to a worker. Open Ocadox brings the full window back.

**Drag the bubble anywhere**, on any screen; Ocadox remembers the spot on this computer, and the chat opens beside it, toward the middle of the screen. The tray menu's *Put the Ocadox circle back in the corner* resets it, and if its screen is unplugged it goes back to the corner on its own.

While the corner chat is on, closing the main window hides it, so the chat, your routines and messages from your phone keep working; quit from Ocadox's tray icon. Turn the bubble off under Limits > Corner chat or from the tray menu (`"corner_chat": false` in `ocadox.config.json`).

## Workers (AI coworkers)

Workers are coworkers that run on your own models, like Skydive's cloud agents but local. Hire one from a template (engineer, tester, writer, marketer, support) or write your own job description, then give it work: start a task with `@ada ...`, use Improve > Workers in the app, or `ocadox worker ask ada "add a pause menu"`.

- **Memory.** Each worker keeps what it learns in `~/.ocadox/workers/<name>/memory.md`, and reads it at the start of every job. Teach it directly (`ocadox worker teach ada "Use tabs, never spaces"`), and it saves its own notes with the `remember` tool. Your corrections win over its own notes. See them with `ocadox worker memory ada`, remove one with `ocadox worker forget ada 3`.
- **Routines.** `ocadox worker routine ada 09:00 --days=mon,fri "Run the tests and fix what fails"`. Routines run while Ocadox is open (the app or `ocadox serve`), in the project it has open.
- **Teamwork.** Each worker knows its teammates and hands them parts of a job with the subagent tool. An engineer can ask the marketer for a launch thumbnail, for example.
- **A log.** Every job is logged with when, where and how it went (`ocadox worker log ada`).

Workers work inside the open project's sandbox like any task, so you review and merge what they change. They take their memory from project to project.

- **A desk of their own.** Each worker has a folder that stays between jobs and projects (`~/.ocadox/workers/<name>/desk`): notes, drafts, plans and pages it read. It uses it with the `desk` tool, and you can look with `ocadox worker desk ada` or the Desk button.
- **Reading the web.** Workers, and agents in general, can search with `web_search` and read pages with `web_read`. With a question, the brain sends the page piece by piece to a quick local model (usually one that's already loaded), which pulls out only what answers it, so a 32K-context model never has to take in a whole site. Only the page is fetched; nothing you write is sent anywhere. Searches go to DuckDuckGo's plain results page (`"web": {"search_url": ...}` to change it, `"web": {"enabled": false}` to turn it off). Offline mode turns it off too. From the terminal: `ocadox web read https://docs.rs/serde --question="how do I rename a field?"`.
- **Messages from your phone.** Make a Telegram bot (message @BotFather, send /newbot), then `ocadox message token <token>` or paste it in the app, and `ocadox message pair` to pair your phone. Send `@ada add a pause menu` and Ada starts on your PC in quiet mode; when the job is done you get a message with what changed and `/merge` or `/discard` to answer. `/workers`, `/status` and `/teach ada ...` work too. Only paired chats are answered. Only the text of your messages goes through Telegram; the code and models stay on your PC, and Ocadox (the app or `ocadox serve`) has to be running.

## Keep models loaded

On one GPU, switching models takes seconds each time. `ocadox keep` shows the best set of your models that fits in VRAM together: the strongest coder first, then whatever adds the most for its size. `ocadox keep on` keeps that set loaded (or name your own: `ocadox keep qwen-27b,granite-3b`), and `ocadox keep off` stops. The same is in the app under Limits.

Kept models load when Ocadox starts and aren't unloaded; with Ollama they're loaded with no time limit. The brain then uses a model that's already loaded unless one that isn't scores more than 10 points higher for that step, and the activity says when it chose not to switch. Images, video and audio still clear the GPU while they run, and the kept models load again afterwards.

## Voices, music and sound effects

Agents can make audio for games, trailers and art videos, all on your computer:

- `speak` says a line in a voice you describe ("gruff old dwarf, slow, amused"), in the voice of a short clip you give it, or in a built-in voice. It uses Qwen3-TTS (Apache 2.0) and saves a `.wav`.
- `make_music` makes instrumentals, or songs with sung lyrics, from 10 seconds to 10 minutes, as `.mp3`, `.wav` or `.flac`. It uses ACE-Step 1.5 (MIT).
- `make_sound` makes game sound effects instantly with a synthesizer, no AI: coin, jump, laser, explosion, hit, powerup, blip and click. Each seed gives a variation, and the same seed always gives the same sound.
- `mix_audio` puts music or a voice-over on a video, for example on a `paint_video` process video. It needs ffmpeg.

The brain routes audio like other work. For each job it picks the engine that fits and is set up (cloning when there's a clip, a designed voice when there's a description), says why in the activity, and records whether it worked, so its scores follow real results. Language models are unloaded while a voice or song is made, and the GPU is used for one job at a time.

Set voices and music up in Improve > Images and video, or with `ocadox audio setup voice,music`. Ocadox downloads uv and keeps a private Python environment in `~/.ocadox/media/audio`, so your own Python isn't touched; on Windows with an NVIDIA card it installs PyTorch with CUDA. Music also needs git. The models download on first use, about 15 GB in all. If you already run ACE-Step, give its address instead (`"audio": {"music_url": "http://127.0.0.1:8001"}`); it must be on your own machine or network. Sound effects need no setup.

From the terminal: `ocadox audio speak "Mind the dark." dwarf.wav --voice="gruff old dwarf"`, `ocadox audio music "calm fantasy village, harp and flute, 90 bpm" village.mp3 --seconds=90`, `ocadox audio sound coin coin.wav --seed=12`, `ocadox audio mix painting.mp4 village.mp3 painting-music.mp4`.

## Work in a copy

Click *Work in a copy* (or run `ocadox copy`) and Ocadox makes a full copy of the project next to it (`<name>-copy`), with every file, including assets git doesn't track, so you can run it. The desktop app reopens on the copy. Ocadox changes the copy while you run and test it; your main repository isn't touched. When it works, click *Bring changes back* (or `ocadox copy back`, from either folder). Anything not yet committed in the copy is committed, and the copy's commits are merged into the main repository. If the same lines changed in both places, nothing changes and Ocadox says which files. *Get main's changes* (`ocadox copy update`) brings the main repository's newer work into the copy. Files git doesn't track stay in the copy.

## Quiet mode

Tick *Quiet* by the task (or `ocadox run "..." --quiet`, `ocadox chat --quiet`, or `"quiet": true` in the config) and the task works to the end without asking you anything. Commands that would need your approval are skipped, the agent is told to find another way, and they're listed at the end so you can run any of them yourself. While it works, there's no step-by-step activity and no popups. When it's done, you get one summary: how it ended, what changed, whether the checks passed, and what was skipped.

## Chat in the terminal

`ocadox chat` keeps a session going in the terminal, the way Claude Code and OpenCode work. Type a task. You see it work, and approve commands as they come up. When it's done, whatever you type next continues the same task, with its changes in place. `/diff` shows the changes so far, `/merge` keeps them, `/discard` throws them away, `/new` starts a fresh task, and `/ask` asks a question without changing anything. `--scope`, `--agent` and `--attempts` work as they do for `ocadox run`, and follow-ups keep the same folder and agent.

## Limit a task to a folder

Type a folder in the *Folder* box by the task (or `ocadox run "..." --scope=src/ui`) and the task can only change files inside it. Agents can still read the whole project, because they often need context from elsewhere. Writes and edits outside the folder are refused, with a message telling the model why. Shell commands start in the folder, and anything a command changes outside it is undone straight away. A final check before you review undoes anything else that slipped through. Your own uncommitted changes outside the folder are never touched. Separate several folders with commas. `"scope": ["src/ui"]` in the config sets a default for every task.

## When a model doesn't fit in the GPU

When a model and its context don't fit in GPU memory, Ollama quietly runs part of it on the CPU, which makes it several times slower. Ocadox checks Ollama every 30 seconds. When a model spills, it warns you once (in the app and the terminal) and shows the share on the CPU on the Models page until it's fixed. Give that model less context, or close other programs using the GPU.

## Only models that can use tools

Ocadox's agents do everything through tool calls, so a model that can't make them fails every task. Ocadox switches those off: models the model check (`ocadox doctor`) found unable to make usable tool calls, and, until they're checked, models Ollama says have no tool support. Some of those still work with tools given as text, so the check tests that too, and a model that passes comes back on. The Models page shows switched-off models as *Can't use tools*. `"require_tools": false` uses every model anyway.

## Checks

Ocadox makes agents prove their work: a task isn't done until the project's checks pass. With no `checker.commands` in the config, it uses the project's own tests, found from its files: `cargo test`, `npm test` (or pnpm, yarn, bun), `pytest`, `go test ./...`, `composer test`, Gradle or Maven, `deno test`, or a Makefile's `test` target. A folder with a Rust crate and a web app gets both. Set `checker.commands` to use your own (faster ones help: they run after every attempt), or `"checker": {"detect": false}` to turn this off.

## When a model gets stuck

Small models fail in ways a bigger one wouldn't, so Ocadox doesn't keep sending the same model back:

- **Handing on.** When a model runs out of turns, goes in circles or errors on a step, the step goes to a different model: the biggest one that fits (size is the best guess at reasoning once the first choice failed), or the next best if it was already the biggest. It skips models that routing holds back, the ones whose tool calls failed the model check and the ones on a slower machine while your main GPU is free, unless nobody else is left. A vision step only goes to another model that can see. While someone else could take over, each model gets 16 turns on a step instead of its full share. The next model starts from where the step started, so half-done or broken edits don't come with it.
- **Fixes go to someone else.** When the checks fail or a step has to be handed on, the models whose work failed sit out the steps that follow, the fix included, until the checks pass. Each of those steps goes to the best of the other models for that kind of work, or back to the best one if no other model does it.
- **Worse fixes are undone.** A fix that breaks the build where before only tests failed is undone, and the next try starts from before it.
- **The fixer starts at the error.** The failure is read like a person would: where each error points (Rust, TypeScript, Python, Go, C/C++ and anything that prints `file:line`), with the lines around it numbered. Reading a long file the error points into starts at the error.
- **Past fixes.** A fix that made the checks pass is kept in `.ocadox/fixes.jsonl`. A new failure that looks like an old one comes with the change that fixed it.
- **Per-language records.** Learned routing keeps each model's record per language too, and uses it once there are a few results.
- **Forgiving tools.** Argument names other agents use (`file_path`, `query`, `old_string`...) work. An edit whose lines match but whose indentation doesn't still lands, at the file's indentation. A tool call the model server couldn't parse is asked for again, and after two, the model gets its tools as text, where Ocadox repairs the JSON itself.

```json
"escalate": { "enabled": true, "turns": 16, "max": 2, "prefer_bigger": true, "revert_worse": true, "past_fixes": true }
```

Two more roles are off by default, since each costs a model call:

- `"agent_brief": true`: before the agent starts, the planning model reads the task and the outline and writes a short brief (where to look, what to change, how to tell it's done).
- `"review": {"enabled": true, "rounds": 1}`: once the checks pass, a model that didn't write the change reviews the diff. Problems it finds go back for one more fix.

A model whose backend isn't listed in `backends` is skipped, with a warning in the app and on the command line, instead of refusing the whole config.

## Best of N

Local attempts cost electricity, not money, so Ocadox can try a whole task several times and keep the one that passes your tests. By default (*Automatic* by the task box) a task gets a second attempt, by another model, only when the first fails its checks. Pick *Best of 3* or *Best of 5*, run `ocadox run --attempts=5 "..."`, or set `"attempts"` in the config. Each attempt works in its own copy of the project, by your coding models in turn; when there are more attempts than models, they go round again with more variety. It stops at the first attempt that passes the checks (`"attempts_stop_on_pass": false` tries them all and keeps the smallest passing change). Without checks, the reasoning model judges the attempts. It helps most on tasks with good tests, where it's the strongest way to make up for smaller models; `ocadox benchmark polyglot --attempts=5` measures how much. In the benchmark the agent never sees the tests, so a judge picks between attempts there, as Aider's rules need.

### Skills

Skills are know-how that agents load when a task needs it. Each is a folder with a `SKILL.md`: a name and a one-line "when to use it" at the top, then instructions, plus any other files the instructions point to (templates, examples, checklists). Agents see every skill's one line and load the rest with the `skill` tool only when the task matches, so a long list costs almost nothing.

```markdown
---
name: releases
description: Use when making a release or changing the version number
---
1. Update the version in Cargo.toml and src-tauri/tauri.conf.json.
2. Add the changes to CHANGELOG.md (see template.md in this folder).
```

Put them in `.ocadox/skills/<name>/` for one project or `~/.ocadox/skills/<name>/` for all of them, or use *New skill* in the Improve drawer. It's the same format OpenCode and Claude use, so skills in `.opencode/skills`, `.claude/skills` and `.agents/skills` work as they are. Five come built in, written for what small models get wrong: **debugging**, **writing-tests**, **ui-pages**, **safe-refactor** and **small-model-habits**. A skill with the same name replaces one. `ocadox skills` lists them.

### Custom agents

Make your own agent with its own instructions, model and tools, in a markdown file. It's the same format as [OpenCode's agents](https://opencode.ai/docs/agents/), so OpenCode agent files work as they are. Put them in `.ocadox/agents/<name>.md` (or `.opencode/agent/`), or use *New agent* in the Improve drawer:

```markdown
---
description: Writes and updates documentation
mode: primary        # primary: start tasks with it; subagent: other agents call it; all: both
model: reason        # a kind of work (code, reason, vision, fast, plan), a model id, or a model tag
tools:               # leave out for every tool, or switch some off
  shell: false
steps: 20            # most turns it gets
---
You write documentation. Read the code first, keep it short, and show an example for each function.
```

Start a task with `@docs ...`, pick it next to the task box, or run `ocadox run --agent=docs "..."`. Agents marked `subagent` or `all` are also listed to every other agent, which can hand them work with the `subagent` tool. Two come built in, and a file with the same name replaces either: **explore** (the fast model, read-only: finds where things are) and **review** (the reasoning model: reads the diff, runs the tests and reports problems without changing files). `ocadox agents` lists them all.

### Tools

Agents work with the same kind of tools as [OpenCode](https://github.com/sst/opencode), passed to the model as real tool definitions (native tool calling, through Ollama's and the OpenAI API's `tools`), so a model can make several calls in one turn and finishes by answering in words:

| Tool | What it does |
|---|---|
| `read` | A file with numbered lines (2000 at a time, `offset`/`limit` to page), or a folder's entries |
| `edit` | Replace `oldString` with `newString` (once, or every time with `replaceAll`). Forgives curly quotes, dash and space variants, trailing spaces, CRLF files and line numbers copied from `read`; when it misses, it shows the closest lines |
| `write` | Create or overwrite a file |
| `shell` | Run a command in the sandbox, optionally in a `workdir`, with a `timeout` |
| `glob` | Files by pattern, newest first |
| `grep` | Lines matching a regex (or `literal` text), filtered by `include`, as `path:line: text` |
| `todowrite` | The agent's own to-do list, shown in the app |
| `skill` | Load a skill's instructions (or one of its files) when the task matches |
| `subagent` | Hand a question to another of your models, which can read and search before it answers |
| `lookup`, `find_code`, `docs`, `browser`, `note` | Language-server lookups, search by meaning, library docs at your versions, a real browser, notes for other steps |

Models that can't take tool definitions get the same tools as text and reply with one JSON object, which Ocadox repairs when it slips. Ocadox switches a model to text mode by itself when its server says it can't do tools, and `ocadox doctor` tests both ways; set `"native_tools": false` on a model to always use text. The older tool names (`read_file`, `edit_file`, `run_command` and so on) still work.

### Build, ask, follow up

The box at the bottom has three modes:

- **Build**: plan, edit, check. Tick *Check the plan before it starts* to edit, remove or add steps (or send the plan back with notes) before any model touches code.
- **Ask**: answers questions about your project and changes nothing.
- **Follow up**: after a run, continues on the same branch ("now add tests"). The changes view shows everything from both.

While a run works, the same box sends it a message; every later step sees it. Runs wait in line (`parallel_runs` lets more than one work at once), and the strip above a run switches between them.

```bash
ocadox run "add rate limiting to the login route" --review
ocadox ask "why does checkout round prices twice?"
```

### Screenshots in the task

Paste or drop up to four images into the task box: a screenshot of a bug, a mockup, an error dialog. The planner is told about them, a vision step reads them, and if the run builds a page the visual check compares the result against them.

### Commit messages

After you merge, the fast model reads what's staged and writes a commit message: a subject line of up to 72 characters and a few lines on what changed. Edit it and press *Commit*, or skip it. Pull requests opened from Ocadox get the same summary.

### Terminal

*Terminal* in the header (or Ctrl+\`) opens a panel at the bottom. It starts on **Commands**, the quick pane: run `git status`, your tests or a dev server in your project or in a task's copy, with colours kept, ↑ and ↓ for history and Ctrl+C to stop.

Next to it you can open real terminals as tabs: **New terminal** (or Ctrl+Shift+\`) opens your shell (PowerShell on Windows), and **ocadox chat** opens the full-screen terminal app inside Ocadox with the same models and settings. They're real terminals, so vim, htop, dev servers and `ocadox chat` all work. Pick where they open with the menu beside the tabs: your project or one of your tasks.

**A task's own terminal.** *Open its terminal* (under a task's status) opens a terminal in that task's copy of the project. Everything its agents run, and each check, shows up there as it happens, and you can type your own commands in the same copy.

**Terminal view.** Like other ADEs: *Terminal view* in the panel makes the terminal fill the window, with your chats and terminals down the side and every task under them; click a task to open its terminal. It opens on `ocadox chat`. *Classic view* at the bottom of the side brings back the brain and composer, and Ocadox remembers which you used last. Until you switch, the app looks exactly as before.

Commands and terminals here are yours, so they skip agent approval and the sandbox. They only open on this computer, not over phone access. The terminal tabs use xterm.js, shipped inside Ocadox (MIT licence) and loaded only when you open one.

### Runs survive restarts

Every run is saved in `.ocadox/runs/` as it goes. Close Ocadox and open it again, and your finished runs are still there to review, merge or discard, with their worktrees and checkpoints. A run that was in the middle of working comes back stopped, with a note saying so; follow up on it to carry on. The last 50 runs are kept.

### Phone access

Turn on *Phone access* in Limits (or `ocadox serve --lan`) and scan the QR code with your phone. On a phone you get Ocadox as a chat (`/m`), in the same look as the desktop app:

- **Chats that remember.** Each chat keeps its conversation, so a follow-up question sees what came before. The menu lists your chats; tap the title to rename or delete one. They're kept with the project in `.ocadox/threads/`.
- **Ask, Do or Plan.** *Ask* answers, streaming as the model writes. *Do* changes the project in its own copy and shows the steps as they run, then what changed, with Merge, See changes and Drop; a second Do in the same chat carries on with that work. *Plan* shows the steps and waits for Start.
- **The brain strip.** The bar under the title has one segment per model, sized by its memory: blue while it's loaded, lit in the scanner's yellow-to-red while it works. Tap it for which model the brain picks for each skill.
- **Pictures, commands, approvals.** Attach photos for the vision model, type `/` for your commands (`/image`, `/voice`...; what they make shows in the chat), and allow or deny a command right where it asks.

The full app is one tap away in the menu (*Open the full Ocadox*). Start a task, approve a command, review and merge while you're away from the desk. It's a pairing link with a long token, it only answers devices on your own network, and the token is kept in `.ocadox/lan-token`, so you can add the page to your home screen and it keeps working. Nothing goes through a cloud relay.

**Away from home: Tailscale.** Install [Tailscale](https://tailscale.com) on your PC and your phone and sign in to both (it's a private network between your own devices). Ocadox finds your PC's Tailscale address on its own: Limits > Phone access shows it, and the code you scan carries it too. Ocadox's models and code stay on your PC either way.

**The Ocadox phone app (Android).** `ocadox-phone.apk` in the [nightly build](https://github.com/kennethyork/Ocadox/releases/tag/nightly) pairs by scanning the same code, remembers your PCs, tries your home network first and Tailscale second, and sends a notification when a task finishes, stops with an error, waits for you, or wants to run a command. See [apps/phone](apps/phone/README.md).

### Project instructions and lessons

Ocadox reads `AGENTS.md` (the format most coding agents share), plus nested `AGENTS.md` files in folders a step works in. Without one, it uses `CLAUDE.md`, `.cursorrules`, `.clinerules`, `.windsurfrules` or `.github/copilot-instructions.md`, so a project set up for another tool works as is.

Under a finished run, **Teach Ocadox something for next time** adds a lesson ("tests go in tests/, not next to the code") that every later step follows. Lessons live in `.ocadox/lessons.md`; `ocadox learn "..."` adds one from the terminal.

### Slash commands

Type `/` for a list. Built in: `/review` (reviews the branch), `/explain`, `/tests`, `/fix`, `/docs`. Add your own as Markdown files in `.ocadox/commands/` or the project's `.claude/commands/`, or for every project in `~/.ocadox/commands/` or `~/.claude/commands/` (so your Claude Code commands work as they are), with `$ARGUMENTS` where the rest of the line goes and an optional first line `mode: ask`. With GitHub set up, `/issue 12` and `/pr 7` also work.

Making commands go straight to the tool, with no plan and no tests, as one step of quick work that the brain gives to a fast model (usually one that's already loaded):

| Command | Makes | Example |
|---|---|---|
| `/image` | an image (add `--quality` for the slow, better preset) | `/image a castle at sunset, pixel art` |
| `/video` | a short clip | `/video waves on a pixel beach, slow pan` |
| `/paint` | a painting from your art engine | `/paint a stormy harbour` |
| `/promo` | a thumbnail, square, portrait, story, banner or poster | `/promo story Block Worlds update: boats` |
| `/voice` | a spoken line | `/voice gruff old dwarf: Mind the dark.` |
| `/music` | a song or instrumental | `/music calm village theme, harp, 90 seconds` |
| `/sound` | game sound effects | `/sound coin, three of them` |
| `/book` | the next chapter of the book in this project (by the writer) | `/book make it tense` |

They work wherever Ocadox takes a task: the app, the corner chat, `ocadox run`, and from your phone (`@ada /image ...`). What they make lands in the task's copy, so you keep it with Merge or drop it.

### Pick what to merge

The changes view has a *Keep* box on every change. Untick what you don't want; only the rest is staged in your project.

### GitHub

Through the `gh` command-line tool (`gh auth login` once), so Ocadox never holds a token:

- `/issue 12` or `ocadox issue 12`: the issue and its discussion become the task.
- **Open a pull request** under a finished run, or `--pr` on the command line: the run is squashed into one commit under your git name, pushed as `ocadox/pr-<run>`, and opened with a summary of the steps (and `Closes #12` when it came from an issue).
- `/pr 7` or `ocadox review-pr 7`: reviews the pull request; **Post on the pull request** (or `--post`) adds the review to it.

### VS Code

`editors/vscode` is a small extension with no build step: start a task or a question from a selection, **review a run's changes right in your files** (each change shows above the lines it replaces, with *Accept* and *Reject*, and the new code on hover; accepting stages just that change and the run stays open), open changes as side-by-side diffs, pick changes to merge, message a running task, and get notified when a run finishes. It also gives **inline completion** from a model Ocadox already has loaded (`autocomplete.model` picks one) and never loads a model for a keystroke while a run works. See [its README](editors/vscode/README.md) to install it; it connects to `ocadox serve` by itself through `.ocadox/serve.json`.

### Scheduled tasks

**Improve → Scheduled tasks**, or in the config:

```json
"schedules": [{ "name": "Nightly lint", "task": "/fix lint warnings", "at": "03:00", "days": ["mon", "wed", "fri"] }]
```

A scheduled run works unattended (commands that need approval are refused) and waits up to an hour for the GPU if something else is running. Its changes stay on a branch for you to review.

### Hooks

Your commands at fixed points. `{file}`, `{files}`, `{command}`, `{state}` and `{branch}` are filled in.

```json
"hooks": {
  "after_edit": ["npx prettier --write {file}"],
  "after_step": ["cargo fmt"],
  "before_command": ["./scripts/allow-command.sh {command}"],
  "after_run": ["notify-send 'Ocadox' 'Run {state}'"]
}
```

A `before_command` hook that exits non-zero blocks the command, and its output tells the model why.

## Keeping local models on track

### Model check

**Improve → Check my models**, or `ocadox doctor`. Each turned-on model is loaded in turn and checked for:

- the context size the server really uses, compared with your config;
- whether it can make Ocadox's tool calls (clean, needs repair, unreliable, broken);
- its real speed;
- known problems with its family (Qwen2.5 models often break tool calls; Qwen3-class models don't).

Results show on each lobe. Ollama models now go through Ollama's own chat API, because its OpenAI-compatible endpoint ignores the context size and silently falls back to 4,096 tokens.

### Faster settings

**Improve → Faster settings**, or `ocadox tune`, writes ready-to-use files to `.ocadox/tune/`:

- `llama-swap.yaml`: one llama-server per llama.cpp model with your context size, flash attention, an 8-bit KV cache, slot saving for the repo cache, and **speculative decoding**: with a small model from the same family when you set `"draft": "path/to/small.gguf"`, otherwise llama.cpp's draft-free n-gram mode, which suits code because code repeats itself. Set `"gguf"` on a model to fill in its file.
- `ollama.env` and `ollama-windows.ps1`: Ollama server settings (flash attention, 8-bit KV cache, a context default big enough for agents). Ollama has no speculative decoding; run the coder through llama.cpp for that.

### Code search

Models get `lookup` (where something is defined and every use) and `find_code` (search by what code does). Search uses keywords out of the box; set a local embedding model to search by meaning too:

```json
"search": { "embed_model": "nomic-embed-text", "embed_backend": "ollama" }
```

`ocadox map`, `ocadox find "..."` and `ocadox symbol <name>` show the same from the terminal.

### Language servers

When a language server is installed, models also get `lookup`: the exact definition of a symbol, every real reference, its type, or its implementations, from the server itself. That tells a `save` function apart from a `save` method with the same name, which a name index can't. Ocadox starts the server on first use and keeps it running. It knows rust-analyzer, pyright (or basedpyright, pylsp), typescript-language-server, gopls, intelephense (or phpactor) and clangd; `ocadox lsp` shows which you have. Without one, `lookup` answers from the tree-sitter index.

### Library docs, offline

Small models guess at APIs. Ocadox gives them the `docs` tool: the README and public signatures (with doc comments) of the exact versions in your lockfile, read from your local package caches: Cargo, npm (`node_modules`), Python virtualenvs, Composer (`vendor`) and Go modules. Nothing is downloaded, and the answers match the versions you actually use.

```bash
ocadox docs                         # which packages are indexed
ocadox docs serde_json from_str     # search one package
```

### Errors right after an edit

After every write, Ocadox runs a quick check for that file's language (`python -m py_compile`, `node --check`, `php -l`, `ruby -c`, `bash -n`, `gofmt -e`, JSON parsing) and, on projects that have them, `cargo check` or the project's own `tsc --noEmit`. Errors go straight back to the model in the same turn. Override per extension with `"diagnostics": {"commands": {"py": "ruff check {file}"}}`.

### Loop guards and budgets

A model that repeats the same call, or goes many turns without changing anything, is told so, then stopped. Whole runs stop at their budget, with a message saying which limit:

```json
"budget": { "max_minutes": 60, "max_tokens": 3000000, "max_kwh": null, "repeat_limit": 3, "stall_turns": 10 }
```

### A real browser

Models have a `browser` tool that opens project pages (or localhost) in headless Chrome or Edge, clicks, types, presses keys and reads the page, and reports console errors. The vision check passes console errors to the reviewer too, and clicks through the flows you describe:

```json
"look": { "flows": [{ "name": "sign up", "steps": [{"click": "#signup"}, {"type": ["#email", "ada@example.com"]}, {"press": "Enter"}, {"shot": "after submit"}] }] }
```

Each `shot` is screenshotted and reviewed.

## Things only a local setup can do

Your GPU is already paid for, so Ocadox spends spare GPU time on getting better at *your* code. Everything here is in the **Improve** drawer of the app and in `ocadox.config.json`. Ocadox logs every run to `.ocadox/` (transcripts, outcomes, finished tasks), and these features learn from that log.

### Your own leaderboard

```bash
ocadox bench mine --skill=code --tasks=8          # replay your last 8 finished tasks on each code model
ocadox bench mine --models=qwen3-14b,devstral-small-2 --apply
```

In a project with no finished tasks yet (or with `--practice`), it uses Ocadox's five built-in practice tasks instead: write a function, fix a bug, rename across files, parse a CSV, add a command-line flag. Each runs in a fresh folder with that model pinned and is graded by tests the model never sees. They need Python 3 installed. They're less specific to your code than your own tasks, so switch over once you have a few finished runs.

Each finished task is replayed from the commit it started on, once per model, with that model pinned and your checks run. Scores: 100 for passing first try, 60 for passing after fixes, 0 otherwise. When the task built a UI, half of each task's score is the vision model's look score, so UI routing favours models whose pages you'd keep. `--apply` (or *Use these scores for routing*) saves them to `.ocadox/scores.json`, so routing follows how models do on your repo, not on public benchmarks.

### Head to head

`ocadox compare` runs the same tasks through Ocadox and through other agents, on your machine with your models, and prints a table you can publish.

```bash
ocadox compare --with=aider,opencode
ocadox compare --agent-mine="my-agent --prompt {task}" --suite=./my-tasks --minutes=20
```

Each agent gets each task alone, in a fresh copy of the starting files, with nobody watching. When it finishes, tests it never saw are copied in and the same check command decides pass or fail for everyone. Aider, OpenCode and Goose are known by name (point them at the same local models Ocadox uses, so the comparison is fair); any other agent works with `--agent-NAME="command {task}"` (`{dir}` and `{task_file}` are filled in too). With no `--suite`, a built-in set of five Python tasks is used: write a function, fix a bug, rename across files, parse a CSV, add a command-line flag. A suite of your own is a folder with one subfolder per task, each holding `task.md`, `check.txt`, `files/` and `hidden/`. Results are saved to `.ocadox/compare/` and the latest table shows in the Improve drawer.

### How you compare with frontier models

`ocadox benchmark polyglot` (or *How you compare with frontier models* in the Improve drawer) runs [Aider's polyglot benchmark](https://github.com/Aider-AI/polyglot-benchmark) on your own models: 225 Exercism exercises in C++, Go, Java, JavaScript, Python and Rust, the same set frontier models have [published scores](https://aider.chat/docs/leaderboards/) on. It follows Aider's rules, so the numbers line up: the agent gets the instructions and the solution files but never the tests or the example solution; the tests then run, and if they fail the agent gets their output and one more try. The headline is the percent passing after two tries.

```bash
ocadox benchmark polyglot --languages=rust,python --limit=3   # a quick look
ocadox benchmark polyglot                                       # all 225: an overnight job
ocadox benchmark polyglot --model=coder-24b                     # one model alone, without the brain
```

No model is called but yours. The exercises are downloaded once with git (to `~/.ocadox/benchmarks`); grading each language needs its tools installed (`pytest`, Rust, Go, Node.js, CMake and a C++ compiler, a Java JDK), and languages you don't have are skipped. The JavaScript tests install their test packages once with npm, and Java's Gradle downloads itself the first time. Results are saved as each exercise finishes, so you can stop and run the same command again to carry on (`--fresh` starts over). Only a full run of all 225 compares directly with the published scores.

### A shared leaderboard

Public benchmarks don't say how a 14B model at Q4 does on real tasks on a 3090. Your own leaderboard does, and you can pool it with other people's:

```bash
ocadox bench share                  # a LocalBench CSV and a submission file, from your latest bench
ocadox bench share --send           # also post it to leaderboard_url
ocadox board-server --port=7890     # host a board: a page, /results.json, and POST /submit
```

A submission holds model names, scores, first-try rates, your GPU and its VRAM: never your task text, file names or code. The board shows each model's median score per kind of work, how many runs it's based on, and which GPUs they came from. Run `ocadox board-server` on any small server and point `leaderboard_url` in `ocadox.config.json` at it.

### Tournaments

```json
"tournament": { "enabled": true, "size": 3, "kinds": ["code"], "only_fixes": false, "visual": true, "pick": "auto" }
```

Several models do the same step, each in its own worktree. The one that passes your checks with the smallest change wins; with no checks, a judge model picks.

For UI steps (`"visual": true`), Ocadox screenshots every entrant's page and the vision model scores them against your brief, references and mockup. Pages that pass your checks are compared first. With `"pick": "you"`, the app shows the pages side by side and you choose; the CLI prints the screenshot paths and asks. If you don't pick within `pick_wait_secs` (15 minutes), the vision model's choice stands. Your picks go into the log as wins and losses, so the night shift learns your taste. Wins and losses go into the log. Steps with a pinned model, or with fewer than two usable models, run normally. `only_fixes` saves GPU time by holding tournaments only after a check fails.

### Doubt highlighting

```json
"doubt": { "enabled": true, "threshold": 0.35 }
```

Ocadox asks the backend for token probabilities (llama.cpp, llama-swap and recent Ollama return them) and marks the lines the model was least sure about with **?** in the changes view. Ocadox compares flagged lines against what you merge, edit or undo, and after about 200 lines per model it sets the threshold per model from your own history (`.ocadox/doubt.json`).

### Repo KV cache

```json
{ "id": "qwen3-14b", "backend": "llamacpp", "slot_cache": true, ... }
```

The system prompt (tools, rules, project outline) stays the same across steps, so its KV cache is saved after the first reply and restored on the next step. Long prompts then start in milliseconds. This needs llama.cpp's `llama-server --slot-save-path ./slots` (directly or behind llama-swap). Ocadox saves one slot per model and repo.

### Electricity receipt

```json
"energy": { "price_per_kwh": 0.15, "currency": "$", "cloud_in_per_mtok": 3.0, "cloud_out_per_mtok": 15.0 }
```

Every run ends with a receipt: time, tokens, measured GPU energy (from nvidia-smi power draw) and what it cost at your rate, next to what the same tokens would have cost on a cloud API.

### Night shift

```json
"night": { "enabled": true, "start": "01:00", "end": "06:00", "min_examples": 20, "bench_tasks": 8 }
```

Mark a model as trainable:

```json
{ "id": "qwen3-14b", ..., "train": { "hf_base": "Qwen/Qwen3-14B", "skills": ["code"] } }
```

Inside the window, when you aren't running anything, Ocadox:

1. Exports steps that passed your checks or that you merged (`train.jsonl`), plus tournament winner/loser pairs (`pairs.jsonl`).
2. Unloads the GPU models and trains a LoRA adapter with `scripts/train_lora.py` (Unsloth if installed, else transformers + peft + trl, QLoRA).
3. Converts it to GGUF with `scripts/convert_lora.py` (set `LLAMA_CPP_DIR` to your llama.cpp checkout), and creates an Ollama model (`ocadox-<id>-night<N>`) with the adapter.
4. Benchmarks it against the base on your recent tasks. It is kept only if it scores higher; otherwise it's deleted.

```bash
pip install unsloth   # or: pip install torch transformers peft trl datasets bitsandbytes
ocadox night            # one shift now
ocadox night export     # just write the training data, to train your own way
```

`train_command` and `convert_command` in `night` can point at any trainer; `{base}`, `{data}`, `{out}`, `{skill}` and `{adapter}` are filled in. Ollama models are supported now; for other backends, use `ocadox night export`.

### Brain packs

Everything Ocadox has learned about running local models well can go in one file someone else can import:

```bash
ocadox pack export "Laravel on a 3090" --description="PHP and Blade work"
ocadox pack show laravel-on-a-3090.ocadoxpack
ocadox pack import laravel-on-a-3090.ocadoxpack
```

A `.ocadoxpack` holds the model lineup and routing, the skill scores your leaderboard measured, lessons, slash commands, the design brief with its reference images, and night-shift adapters. You choose which parts go in (`--no-adapters` leaves out the big files). Importing shows what's inside first and never replaces what you have: models you already have are skipped, scores only fill gaps, and lessons and commands are added alongside yours. Adapters are recreated in your Ollama on top of the base model you have. It's also in the Improve drawer.

### Your house as the cluster

Have a second computer with a GPU? Run `ocadox node` on it, then add it in Limits → Machines with the address and token it prints. Ocadox reads its GPU, finds the models it has pulled, and from then on routes to them like any other: each machine has its own VRAM budget, so a planner on the laptop and a coder on the desktop can both be loaded at once. Its stats show next to yours. Only machines on your own network can be added.

### Run your models on a VPS or a rented GPU

Ocadox and your code stay on your PC; the models can run on a GPU server you rent (a GPU VPS, or a pod on a GPU rental site) or own elsewhere. It's reached privately over [Tailscale](https://tailscale.com), which Ocadox counts as your own network, so nothing listens on the server's public address. Only each step's prompt goes to the server, as with any machine you add.

1. On the server, as root:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/kennethyork/Ocadox/main/scripts/gpu-node.sh | sh
   ```

   It installs the NVIDIA driver if a VPS lacks one (then asks you to reboot and run it again), Tailscale, Ollama, and `ocadox node` as a service, and pulls models that fit the GPU (`MODELS="..."` picks others). In a pod (a container: no driver install, no services), it runs Tailscale in its userspace mode; set `TS_AUTHKEY` to sign in without a browser, and run it again when the pod restarts.
2. On your PC (signed in to the same Tailscale): `ocadox machines add <address> <token>` with what it printed, or Limits > Machines > Add a machine.
3. Choose where models run: Limits > Machines > **Models run on**, or

   ```bash
   ocadox machines run elsewhere   # only the VPS / rented GPUs: your 3090 stays free
   ocadox machines run both        # every machine; the brain picks
   ocadox machines run here        # only this computer (the others are kept)
   ```

With both, a machine's `speed` (1.0 is as fast as this computer) keeps work on your fast GPU while it's free and hands it to the slower one while the fast one is busy. Ocadox sets it for old datacenter GPUs it recognizes (a Tesla K80 is 0.2); change it in Limits or with `ocadox machines speed <id> <0.05-1>`. A machine with several GPUs counts all of them.

**A Tesla K80.** Current Ollama doesn't support the K80, so on a K80 the script runs [ollama37](https://github.com/dogkeeper886/ollama37) instead, a fork of Ollama that does (same API), in Docker with NVIDIA's container toolkit and the 470 Tesla driver, the K80's last. It turns on persistence mode and caps each GPU at 110 W (of 149; `K80_POWER_W` changes it) at every boot, because a K80 that runs hot or draws too much drops off the bus (NVIDIA error 79) until the server restarts. If that happens anyway, the server's line in the top bar says the GPU stopped answering, its models get no work until it's back, and *Status* shows the error from the kernel log. With *Ocadox all the time*, the server also makes pictures, video and voices on the K80: the image maker and [kokoro.cpp](https://github.com/simonfxr/kokoro.cpp) are built for it, with K80 settings (Flux.1 schnell made smaller, about 768 px, minutes an image; Wan 2.1 1.3B 480p clips, an hour or more each, given up to 8 hours; Kokoro's 54 voices, since Qwen3-TTS needs PyTorch, which dropped the K80). Long jobs say they're still going every five minutes. Music stays on the processor. It always pulls the newest ollama37 build (`dogkeeper886/ollama37:latest`), makes sure ollama37 really sees the K80 (it creates the CUDA device files the 470 driver sometimes leaves out, at every boot too, and stops with a clear message rather than let models run on the CPU), and `ocadox vps update` (or Update in the app) moves it to a newer build when there is one, keeping your models. Its two 12 GB GPUs count as 24 GB; a model that fits in 12 GB runs faster than one split across both. It uses all 24 GB: the big models are split across both GPUs, and are mixture-of-experts models where possible (only a few billion of their weights work on each word, which keeps a K80 quick enough), while the smaller ones fit one GPU each so two run at once. In order: `qwen3-coder:30b` (code), `gpt-oss:20b` (planning and reasoning), `qwen3:14b`, `qwen3.5:9b`, `granite4.2:3b` (quick answers), `qwen3-vl:8b` and `gemma4:26b` (pictures), and `deepseek-r1:14b` (reasoning). ollama37 is an older Ollama, so each model is tried once after it downloads; one that won't run there is removed and its stand-in is pulled instead (`glm-4.7-flash` or `qwen3:14b` for code, `magistral:24b` or `deepseek-r1:14b` for reasoning, `mistral-small3.2:24b` or `qwen3-vl:8b` for pictures, `qwen3:8b`, `gemma4:e4b`, `lfm3:1.7b`). It's about 85 GB of disk, most useful first; a model is skipped when less than 12 GB is free. With llama.cpp too, it gets `Qwen3-Coder-30B-A3B` across both GPUs. Other GPUs get a lineup sized to their memory, also with a lobe for each kind of step.

### Set up and manage it from Ocadox

You don't have to log in to the server yourself: Limits > Machines > **Set up a VPS or rented GPU**, or `ocadox vps`, does it over SSH, with the `ssh` program your system already has (Windows 10 and later, macOS and Linux include it).

**Connecting is one step.** Paste the server the way your provider sent it (`root@203.0.113.5`, `root@203.0.113.5:2222`, or the whole `ssh -p 2222 root@203.0.113.5` line) and its password, and press *Connect*. Ocadox logs in with the password once, adds its own SSH key to the server, and from then on uses the key; the password isn't saved anywhere. Then it goes straight on to choosing what runs there. If the server has no password (some providers only take keys), Ocadox shows one line to paste into the provider's web console, and *Connect* works after that.

```bash
ocadox vps add root@203.0.113.5     # connects; asks for the password once if the server doesn't know Ocadox's key yet
ocadox vps setup --server           # driver (it reboots the server once and carries on), Tailscale, ollama37 on a K80, models, Ocadox all the time
ocadox vps setup --data-dir=/mnt/data   # models, Docker's storage and builds on a bigger disk mounted at /mnt/data (what's there already moves)
ocadox vps status                   # GPU, services, models, disk
ocadox vps pull-model qwen3:14b     # or a GGUF for llama.cpp: unsloth/Qwen3-14B-GGUF/Qwen3-14B-Q4_K_M.gguf
ocadox vps restart k80 ollama37     # or ocadox, ocadox-node, ocadox-llama-swap, ollama, vllm, tailscaled
ocadox vps logs k80 ocadox            # a service's log
ocadox vps update                   # the newest Ocadox there
ocadox vps push                     # this project and what your brain learned, to its Ocadox (which then works on it)
ocadox vps pull                     # its work and what its brain learned, back here
```

The setup shows each step as it goes, and the Tailscale sign-in link as a link (or give it a Tailscale auth key). When it finishes, Ocadox adds the server to your machines. It can run more than Ollama: `--servers="ollama llamacpp vllm"` adds llama.cpp (built for the K80 there, with llama-swap switching between its GGUF models) and vLLM (newer GPUs only); Ocadox adds each as a backend, with the scores of models it knows. Push and pull go over git through SSH, so no GitHub is needed: push refuses to overwrite changes the server's copy hasn't committed, and pull fast-forwards or leaves the server's work in the branch `vps/<name>` for you to merge. The servers are listed per computer in `~/.ocadox/vps.json`; SSH uses a key Ocadox makes (`~/.ocadox/ssh`) or yours. Setting up and managing a server only works from the computer Ocadox runs on, not over phone access.

Once a server is one of your machines, it gets its own line in the top bar under this computer's: its GPU memory, how busy the GPU is and how hot, power, CPU load and RAM, updated every five seconds (or *Offline* and why). The phone chat shows the same in its brain sheet.

### Ocadox on the VPS, all the time (works with your PC off)

To keep making things with your PC shut down, run Ocadox itself on the server too. Your projects then live there (sync them with your PC through git), and you use it from the Ocadox phone app, a browser, or your PC, over Tailscale. The brain, governor, workers, routines and Telegram all run there, with the models on its GPU.

```bash
# On your PC first, so the server's brain starts with what yours has learned:
ocadox pack export my-brain --no-adapters      # then copy my-brain.ocadoxpack to the server

# On the server, as root:
curl -fsSL https://raw.githubusercontent.com/kennethyork/Ocadox/main/scripts/gpu-node.sh \
  | SERVER=1 REPO=https://github.com/you/your-project PACK=/root/my-brain.ocadoxpack sh
```

It does everything above, then clones the project (or starts an empty one), runs `ocadox setup --only-pulled` there (just the models on that GPU), imports the pack's learned scores, lessons and commands (`--no-lineup` leaves your 3090's model list behind), and runs `ocadox serve --bind=tailscale` as a service that restarts with the server. It ends by printing the code to scan with the Ocadox phone app; `ocadox pair` prints it again any time.

**Everything on a K80.** The language models run on it through ollama37. Images do too: on a K80 the script builds stable-diffusion.cpp for it (CUDA 11.4, the K80's architecture) in ollama37's build image and points Ocadox at it (`IMAGES=0` skips this); expect minutes per image. Voices and music use PyTorch, which no longer supports the K80, so Ocadox runs them on the server's processor there instead (slower, and music wants plenty of memory).

### Offline mode you can verify

Models are always local. Offline mode covers everything else: turn it on in Limits, with `ocadox offline on`, or with `"offline": true` in the config, and Ocadox refuses any connection outside your network (GitHub, MCP servers that need the web), and agent commands run with networking off. The panel lists every connection Ocadox has made since it started, which backends are local, and anything that would break the promise, so you can check rather than trust it.

### Parallel steps

When a plan has steps that don't depend on each other, use different models, touch different files, and fit in VRAM together (on one GPU or across machines), Ocadox runs them at the same time, each in its own copy of the worktree, and folds the results back in as they finish. If two steps clash after all, the later one simply goes again on the updated code. Set `parallel_steps` (default 2) and `governor.max_concurrency` to control it.

## Working on Ocadox with Ocadox

Ocadox can work on its own code. Run `scripts\self-host.ps1` (Windows) or `bash scripts/self-host.bash` (macOS, Linux, or Git Bash on Windows) from your copy of the repository: it makes a second copy next to it (`Ocadox-dev`) for Ocadox to edit, reuses your model setup, and sets quick checks (`cargo check` and the engine's unit tests) so each attempt is checked in seconds rather than minutes. Ocadox never edits the folder the app you're running was built from. When you like its changes, pull them into your main copy with `git pull ../Ocadox-dev main`.

On Windows, copy `scripts\Ocadox-dev.bat` to your desktop and double-click it. Each time, it updates your copy from GitHub, rebuilds `ocadox`, refreshes `Ocadox-dev`, and opens Ocadox on it (the desktop app if you have it, otherwise in your browser). If your copy isn't in `D:\Documents\Ocadox`, edit the `OCADOX` line at the top.

`AGENTS.md` tells agents how the code is laid out and what the rules are, and the `ocadox-dev` skill (in `.agents/skills/`) has step-by-step recipes for the usual changes. Small, specific tasks work best, like an item from `notes/good-first-issues.md`.

## Reporting a problem

`ocadox report` writes one file with your Ocadox and OS version, hardware, backends and whether they answer, each model's availability and fit, how each model's steps have gone, errors from recent runs, and your config with keys and tokens removed. Your task text and code are left out (`--tasks` adds the task text). Attach it to a [bug report](https://github.com/kennethyork/Ocadox/issues/new/choose).

## Releasing

Run `scripts/bump.sh <version> --push` (for example `scripts/bump.sh 0.5.0 --push`). Once CI passes on main, the Release workflow tags the version, builds everything, checks the desktop builds and publishes the release; nothing to press. Pushing a tag `v<version>` by hand, or *Run workflow* on the Release workflow, does the same. To make installed apps update themselves, generate an updater key once:

```bash
npx @tauri-apps/cli signer generate -w ~/.tauri/ocadox.key
```

Then, in the repository's Settings > Secrets and variables > Actions, add the private key as the secret `TAURI_SIGNING_PRIVATE_KEY` (and its password as `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`), and the public key as the variable `TAURI_UPDATER_PUBKEY`. Code-signing certificates for macOS and Windows are optional secrets listed at the top of `.github/workflows/release.yml`; without them the installers are unsigned.

The website is `docs/`, which GitHub Pages serves from `main` (Settings > Pages > Deploy from a branch, `main`, `/docs`). Its `/docs` page, `docs/docs/index.html`, is made from this README by `scripts/site_docs.py`; the Docs page workflow remakes and commits it whenever the README changes.

## How a run works

1. **Plan.** The planning lobe reads the task and the repo map, and returns up to 8 steps with kinds, files and dependencies.
2. **Route.** Each ready step is routed. Steps whose model is already in VRAM go first.
3. **Work.** The lobe loops on tool calls (`read`, `glob`, `grep`, `edit`, `write`, `shell`, `subagent` and the rest, plus MCP tools) until it finishes the step. A coding step that says it's done has to pass the checks first. Each finished step is a git checkpoint.
4. **Check.** Your checker commands run. On failure, the brain plans a fix with the error in hand, up to `max_retries` times.
5. **Learn.** Pass and fail are recorded per model per kind of step. A failure is blamed on the steps whose files the error mentions, or on the planner if it mentions none.
6. **Review.** Open *Review changes* to see the diff, then merge, undo the last step, or discard the run.

## Layout

```
crates/ocadox-core/        The engine (library)
  src/engine.rs          Wiring + the API the UI calls (Engine::call)
  src/orchestrator.rs    Plan → route → work → check → fix
  src/specialist.rs      One lobe's tool-calling loop
  src/router.rs          Rules, scores, learned routing; pins
  src/scheduler.rs       VRAM residency, LRU eviction, LoRA adapters
  src/hw/                Monitor (nvidia-smi, /proc), governor, VRAM estimator
  src/sandbox.rs         Worktrees, checkpoints, approvals, bwrap/Docker
  src/repair.rs          Tool-call repair for small models
  src/look.rs            Screenshots, vision review + score, fix rounds, page comparison
  src/design.rs          Design brief and style references
  src/context.rs         AGENTS.md and friends, lessons
  src/symbols.rs         Tree-sitter repo map, ranking, symbol lookup
  src/search.rs          Code search (BM25 + optional embeddings)
  src/hooks.rs           Hooks and slash commands
  src/schedules.rs       Scheduled tasks
  src/doctor.rs          Model check
  src/tune.rs            Faster backend settings
  src/guard.rs           Loop guards and run budgets
  src/diagnostics.rs     Error checks after each edit
  src/patch.rs           Merging only the changes you pick
  src/github.rs          Issues, pull requests, reviews (gh)
  src/browser.rs         Headless browser over the DevTools protocol
  src/ledger.rs          Run log: transcripts, outcomes, finished tasks
  src/bench.rs           Personal leaderboard (replays your tasks)
  src/tournament.rs      Several models per step; checks or a judge pick
  src/doubt.rs           Low-confidence lines + learned thresholds
  src/failure.rs         Reads failed checks: where each error points, how bad, past fixes
  src/nightshift.rs      Overnight LoRA training, gated by your leaderboard
  src/tools.rs           Agent tools
  src/repomap.rs         Project outline; budget.rs: context compaction
  src/mcp.rs             Minimal stdio MCP client
  src/runstore.rs        Saving runs so they survive restarts
  src/setup.rs           Setup wizard: GPU, backends, lineup, downloads
  src/net.rs             Offline mode and the connection report
  src/docs.rs            Library docs from your lockfile and package caches
  src/server.rs          Browser mode, phone access, `ocadox node`, the leaderboard board (axum + SSE)
  src/cluster.rs         Other machines' GPUs
  src/pack.rs            Brain packs
  src/compare.rs         Head-to-head harness and the built-in task suite
  src/leaderboard.rs     Sharing and pooling leaderboard results
  src/benchmark.rs       Aider's polyglot benchmark, run Aider's way
  src/agents.rs          Custom agents (OpenCode's file format)
  src/skills.rs          Skills (SKILL.md folders) and the built-in ones
  src/lsp.rs             Language-server client for the lookup tool
  src/terminal.rs        The terminal pane
  src/report.rs          ocadox report
  src/hw/gpu.rs          Nvidia, AMD and Apple Silicon readers
  src/backends/          OpenAI-compatible backend, demo backend
  tests/engine.rs        Routing, scheduling, sandbox, import, end-to-end run
crates/ocadox-cli/         The `ocadox` command
src-tauri/               The desktop app
ui/                      Vanilla HTML, CSS, JS (scan.js draws the brain)
editors/vscode/          The VS Code extension
scripts/                 LoRA training and GGUF conversion for the night shift
docs/                    The website (GitHub Pages serves this folder)
notes/                   Field-test checklist, launch drafts, good first issues
```

## Roadmap

- Intel Arc GPUs, and AMD on Windows, in the monitor
- JetBrains and Neovim plugins
- One-click LocalBench runs against the current model set
- Night shift for llama.cpp and llama-swap models (Ollama only for now)
- DPO on tournament pairs, not just SFT

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Bug reports are most useful with your GPU, backend, models and quants.

## License

GNU Affero General Public License v3.0 (AGPL-3.0-only): you can use, change and share Ocadox, and if you share a changed version, or run one for other people over a network, you must make its source available under the same license. See `LICENSE`. The bundled Schibsted Grotesk font is under the SIL Open Font License (`ui/fonts/OFL-LICENSE.txt`).
