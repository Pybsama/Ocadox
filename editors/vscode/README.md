# Lobe for VS Code

Drive Lobe from your editor. It talks to the Lobe app open on the same project folder (or `lobe serve` running in it), so there's one Lobe and one schedule for your GPU.

- **Chat sidebar** (the Lobe icon in the activity bar, or Ctrl+Alt+L): Ask about the project or switch to Do. Each task shows its steps as they go and which of your local models the brain picked for each one, then **Review in editor**, **Show changes**, **Merge** or **Drop it**. A message in Do after a finished task continues it. Type `/` for commands (`/image`, `/music`, `/review` and your own) and `@` for files; start with `@ada` to give the job to a worker. The code selected in the editor goes along unless you untick *Selection*.
- **Workers** at the bottom of the sidebar: hire one, give it a job, or teach it something to remember.
- **Fix with Lobe**: the lightbulb on any error or warning offers *Fix with Lobe* (that problem) and *Fix all problems in this file with Lobe*. The problems and the code around them go to Lobe, which fixes them in its copy and runs your tests.

- **Start a task** from the command palette, or right-click a selection: **Do something with the selection** or **Ask about the selection**. The selected code goes along with the task.
- **Show the run's changes** opens each changed file as a side-by-side diff against your project.
- **Merge changes** lists every change in the run; untick the ones you don't want and only the rest are staged.
- **Tell the running task something**: every later step sees it.
- A status bar item shows what Lobe is doing; you get a notification when a run finishes or its plan is ready to check. Answers to questions open beside your code.
- **Inline completion** from a model Lobe already has loaded (set `autocomplete.model` in `lobe.config.json` to choose one). It never loads a model just for a keystroke while a task is running.

## Install

1. Open the Lobe app on your project folder, or run `lobe serve` in it. Either writes `.lobe/serve.json`, which the extension reads to connect.
2. Install the extension, either way:
   - Copy this folder to your extensions folder as `kennethyork.lobe-0.3.0`
     (Windows: `%USERPROFILE%\.vscode\extensions\`, macOS/Linux: `~/.vscode/extensions/`), then restart VS Code.
   - Or package it: `npx @vscode/vsce package` in this folder, then `code --install-extension lobe-0.3.0.vsix`.

If Lobe runs somewhere else (another machine through an SSH tunnel), set `lobe.url` and `lobe.token` in your settings.

## Reviewing in the editor

When a run finishes, choose *Review in editor* (or run **Lobe: Review changes in the editor**). Each change appears above the lines it would replace, with **✓ Accept** and **✗ Reject**; hover to see the new code. Accepting stages that one change in your project and leaves the run open for the rest. Files with several changes also get *accept all* and *reject all* at the top. **Lobe: Stop reviewing in the editor** clears it.
