# Lobe for VS Code

Drive Lobe from your editor. It talks to `lobe serve` running in the same project.

- **Start a task** from the command palette, or right-click a selection: **Do something with the selection** or **Ask about the selection**. The selected code goes along with the task.
- **Show the run's changes** opens each changed file as a side-by-side diff against your project.
- **Merge changes** lists every change in the run; untick the ones you don't want and only the rest are staged.
- **Tell the running task something**: every later step sees it.
- A status bar item shows what Lobe is doing; you get a notification when a run finishes or its plan is ready to check. Answers to questions open beside your code.
- **Inline completion** from a model Lobe already has loaded (set `autocomplete.model` in `lobe.config.json` to choose one). It never loads a model just for a keystroke while a task is running.

## Install

1. In your project, start Lobe: `lobe serve`. It writes `.lobe/serve.json`, which the extension reads to connect.
2. Install the extension, either way:
   - Copy this folder to your extensions folder as `kennethyork.lobe-0.1.0`
     (Windows: `%USERPROFILE%\.vscode\extensions\`, macOS/Linux: `~/.vscode/extensions/`), then restart VS Code.
   - Or package it: `npx @vscode/vsce package` in this folder, then `code --install-extension lobe-0.1.0.vsix`.

If Lobe runs somewhere else (another machine through an SSH tunnel), set `lobe.url` and `lobe.token` in your settings.

## Reviewing in the editor

When a run finishes, choose *Review in editor* (or run **Lobe: Review changes in the editor**). Each change appears above the lines it would replace, with **✓ Accept** and **✗ Reject**; hover to see the new code. Accepting stages that one change in your project and leaves the run open for the rest. Files with several changes also get *accept all* and *reject all* at the top. **Lobe: Stop reviewing in the editor** clears it.
