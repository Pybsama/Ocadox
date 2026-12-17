# Launch drafts

Post these after the field-test week (see `docs/field-test.md`), once the
comparison table has your real numbers. Fill in every `[…]`; don't post a
number you didn't measure.

Order that tends to work: r/LocalLLaMA first (the people who'll actually try
it), fix what they hit for a few days, then Show HN.

---

## r/LocalLLaMA

**Title:** I built an open-source coding agent that splits each task across several local models on one GPU

**Post:**

I've been building Ocadox, a coding agent made for local models instead of
adapted to them.

The idea: instead of one model doing everything, a small "brain" model splits
your task into steps and each step goes to whichever of your models is best at
that kind of work. A coder for edits, a reasoner for debugging, a vision model
that looks at the page it built. A VRAM-aware scheduler swaps them through the
card, so on my 3090 the whole lineup fits in 24 GB.

Things it does that only make sense locally:

- It replays your own finished tasks on each model and routes by how they do
  on *your* repo, not public benchmarks (`ocadox bench mine`).
- Overnight it can train a small LoRA on the work you merged, and keeps it only
  if it beats what you have on that leaderboard.
- Offline mode blocks anything leaving your network and lists every connection
  it made, so you can check it.
- Hardware limits: VRAM budget, power cap, temperature limit, pause while a
  game runs.
- A second PC's GPU can join in with `ocadox node`.

Head to head on my machine ([GPU], [models]), same 5 tasks, unattended, hidden
tests:

[paste the table from `ocadox compare --with=aider,opencode`]

Works with Ollama, llama.cpp/llama-swap, LM Studio, vLLM. Nvidia on
Windows/Linux, Apple Silicon, AMD on Linux. Rust engine, Tauri app, plain
HTML/CSS/JS UI, Apache 2.0.

Repo: https://github.com/kennethyork/Ocadox
Try it without models: `ocadox serve --demo`

What I'd most like to hear: which models you'd put in which role on your card,
and where small models trip over the tool calls.

---

## Show HN

**Title:** Show HN: Ocadox – a coding agent that routes each step to a different local model

**Text:**

Ocadox is an open-source coding agent for models running on your own hardware.
A small planner splits a task into steps tagged by kind (code, reason, vision,
fast), and a router sends each one to whichever local model is best at it and
fits in VRAM right now, loading and unloading models as it goes.

Because everything is local, it can do things a cloud agent can't: replay
your own past tasks on each model to rank them on your codebase, fine-tune an
adapter overnight and keep it only if it measurably helps, and prove offline
operation by logging every connection.

On [GPU] with [models], on 5 tasks graded by tests the agents never saw:
[Ocadox x/5, Aider y/5, OpenCode z/5]. The harness ships with it
(`ocadox compare`), so you can check this on your own setup.

Rust engine, Tauri desktop app, vanilla JS UI, CLI and a VS Code extension.
Apache 2.0. https://github.com/kennethyork/Ocadox

---

## Short post (Bluesky, X, Mastodon)

Ocadox: an open-source coding agent for local models. A small brain model splits
the task; each step goes to the local model best at it, swapped through one
GPU. On my [GPU]: [Ocadox x/5 vs Aider y/5] on hidden tests.
https://github.com/kennethyork/Ocadox

---

## Before posting

- [ ] Field-test week done, issues from it fixed
- [ ] A release published (installers + `ocadox` downloads), auto-update key set
- [ ] Site live (Settings > Pages > Source: GitHub Actions)
- [ ] README screenshot shows the current app
- [ ] A 60-second screen recording of a real run, linked from the README and site
- [ ] Issues turned on, `good first issue` labels on the items in `docs/good-first-issues.md`
