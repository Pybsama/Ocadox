# Field-test week

Everything in Ocadox has passed its tests against simulated models. This week
is about real models on a real card. The goal is a list of what broke and
one honest comparison table.

Keep a plain notes file open all week. For anything that goes wrong, write
one line: what you asked, what happened, and the run id. Then run
`ocadox report` and keep the file it writes.

## Day 1: setup

- [ ] Pull the latest Ocadox and build it (or install a release).
- [ ] In a real project, run `ocadox setup`. Did it find the 3090 and Ollama? Was the suggested lineup sensible? How long did the downloads take?
- [ ] `ocadox doctor`: which models fail the tool-call check? Note them.
- [ ] `ocadox tune` and apply what it suggests. Is it faster?
- [ ] `ocadox lsp`: install whatever servers your projects need (rust-analyzer, typescript-language-server, intelephense, pyright).

## Days 2 to 4: real work

Use Ocadox for work you'd actually do, in three projects of different kinds.
Something like Aehelgard (game logic), KreateMix (a PHP web app) and
Seedworks (UI and images). Aim for 15 or more tasks in total, a mix of:

- [ ] A bug fix where you know the cause
- [ ] A bug fix where you don't
- [ ] A small feature across 2 or 3 files
- [ ] A UI change, including one started from a pasted screenshot
- [ ] A rename or refactor
- [ ] An "Ask" question about how something works
- [ ] A follow-up on a finished run
- [ ] A run reviewed and accepted change by change in VS Code
- [ ] One scheduled task left to run overnight

For each, note:

- Did it finish? Did the checks pass? Would you merge it as it is?
- Which step went wrong, if any, and which model it was on
- Time taken, and whether model swapping took most of it
- Any error message you didn't understand

Watch especially for:

- Small models looping or calling tools badly. Do the loop guards stop them?
- Plans that are too big, too small, or put steps in the wrong order
- Steps routed to the wrong model
- VRAM: does anything fail to load? Does the scheduler thrash?
- The vision check: does it catch real problems, or invent them?

## Day 5: measure

- [ ] `ocadox bench mine --skill=code --tasks=8` (and once with `--skill=reason`). Do the rankings match how the week felt?
- [ ] Install Aider and OpenCode, pointed at the same Ollama models.
- [ ] `ocadox compare --with=aider,opencode`. This is the table for the launch post.
- [ ] Optional: write 3 tasks from your own projects as a suite (see the README) and compare on those too.

## Day 6: the rest

- [ ] Offline mode on for a day of work. Does the connection list show only your machine?
- [ ] Phone access: start a task and merge from your phone.
- [ ] If you have a second PC with a GPU: `ocadox node` on it, add it, and run a task that uses both.
- [ ] One night shift. Did it train anything? Did the adapter win?
- [ ] Export a brain pack and import it into a fresh project.

## Day 7: bring it back

Start a new chat with Claude and paste:

1. Your notes file
2. The `ocadox report` files from the problems
3. The `ocadox compare` table and the `ocadox bench mine` results

Ask for the problems to be fixed in order of how often they happened. After
that, the launch checklist is in `notes/launch.md`.
