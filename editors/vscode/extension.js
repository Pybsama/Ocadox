// Lobe for VS Code. Talks to `lobe serve` running in the same project.
// Plain JavaScript and the VS Code API only: no build step, no dependencies.
'use strict';
const vscode = require('vscode');
const fs = require('fs');
const path = require('path');

let status;
let lastStates = {};
// Runs started from here: tell the person when they end, even if it happens between two polls.
const mine = new Set();
let conn = null;

function root() {
  const f = vscode.workspace.workspaceFolders;
  return f && f.length ? f[0].uri.fsPath : null;
}

// Where is the server? Settings first, then .lobe/serve.json written by `lobe serve`.
function connection() {
  const cfg = vscode.workspace.getConfiguration('lobe');
  if (cfg.get('url') && cfg.get('token')) return { url: cfg.get('url').replace(/\/$/, ''), token: cfg.get('token') };
  const r = root();
  if (!r) return null;
  try {
    const j = JSON.parse(fs.readFileSync(path.join(r, '.lobe', 'serve.json'), 'utf8'));
    return { url: j.url, token: j.token };
  } catch {
    return null;
  }
}

async function call(method, ...args) {
  conn = conn || connection();
  if (!conn) throw new Error('Lobe isn’t running for this project. Start it with `lobe serve` in the project folder.');
  let res;
  try {
    res = await fetch(`${conn.url}/api/${method}`, { method: 'POST', headers: { 'content-type': 'application/json', 'x-lobe-token': conn.token }, body: JSON.stringify(args) });
  } catch {
    conn = null;
    throw new Error('Couldn’t reach Lobe. Is `lobe serve` still running?');
  }
  if (res.status === 401) { conn = null; throw new Error('Lobe was restarted. Run “Lobe: Reconnect”.'); }
  const j = await res.json();
  if (!j.ok) throw new Error(j.error);
  return j.result;
}

async function safe(fn) {
  try { return await fn(); } catch (e) { vscode.window.showErrorMessage(e.message); return null; }
}

function selectionContext(editor) {
  if (!editor || editor.selection.isEmpty) return '';
  const doc = editor.document;
  const rel = vscode.workspace.asRelativePath(doc.uri);
  const s = editor.selection;
  return `\n\nThe selected code in ${rel}, lines ${s.start.line + 1}-${s.end.line + 1}:\n\`\`\`${doc.languageId}\n${doc.getText(s)}\n\`\`\``;
}

async function startTask(opts = {}) {
  const editor = vscode.window.activeTextEditor;
  const text = await vscode.window.showInputBox({
    prompt: opts.ask ? 'What do you want to know?' : 'What should Lobe build? Start with / for a command, like /tests.',
    placeHolder: opts.ask ? 'e.g. Why does this return null for new users?' : 'e.g. Add input validation here',
  });
  if (!text) return;
  let mode = opts.ask ? 'ask' : 'build';
  let review = false;
  if (!opts.ask && !opts.quick) {
    const pick = await vscode.window.showQuickPick([
      { label: 'Build', description: 'Plan, edit and check', mode: 'build' },
      { label: 'Build, but let me check the plan first', mode: 'build', review: true },
      { label: 'Ask', description: 'Answer without changing anything', mode: 'ask' },
    ], { placeHolder: 'How should Lobe handle it?' });
    if (!pick) return;
    mode = pick.mode; review = !!pick.review;
  }
  const task = text + (opts.withSelection ? selectionContext(editor) : '');
  const r = await safe(() => call('startRun', task, { mode, review }));
  if (r) {
    mine.add(r.runId);
    vscode.window.setStatusBarMessage(`Lobe started: ${text.slice(0, 60)}`, 4000);
    setTimeout(poll, 800);
  }
}

function latestRun(state) {
  const runs = (state.runs || []).filter(r => !String(r.state).startsWith('replay'));
  return runs[runs.length - 1];
}

async function showChanges() {
  const st = await safe(() => call('state'));
  if (!st) return;
  const run = latestRun(st);
  if (!run || run.mode === 'ask') { vscode.window.showInformationMessage('No run with changes yet.'); return; }
  const files = await safe(() => call('hunks', run.id));
  if (!files || !files.length) { vscode.window.showInformationMessage('This run hasn’t changed anything yet.'); return; }
  const pick = await vscode.window.showQuickPick(files.map(f => ({ label: f.path, description: `${f.hunks.length} change${f.hunks.length === 1 ? '' : 's'}`, f })), { placeHolder: 'Open a file’s changes' });
  if (!pick) return;
  const r = root();
  const left = vscode.Uri.file(path.join(r, pick.f.path));
  const right = vscode.Uri.file(path.join(run.root, pick.f.path));
  const leftUri = fs.existsSync(left.fsPath) ? left : vscode.Uri.parse('untitled:' + pick.f.path + ' (new)');
  await vscode.commands.executeCommand('vscode.diff', leftUri, right, `${pick.f.path}: your project ↔ Lobe`);
}

async function merge() {
  const st = await safe(() => call('state'));
  if (!st) return;
  const run = latestRun(st);
  if (!run || run.mode === 'ask' || ['merged', 'discarded'].includes(run.state)) { vscode.window.showInformationMessage('No run waiting to be merged.'); return; }
  const files = await safe(() => call('hunks', run.id));
  if (!files || !files.length) return;
  const items = [];
  for (const f of files) {
    f.hunks.forEach((h, i) => {
      const first = h.split('\n').find(l => (l.startsWith('+') || l.startsWith('-')) && !l.startsWith('+++') && !l.startsWith('---')) || h.split('\n')[0];
      items.push({ label: `${f.path} #${i + 1}`, description: first.slice(0, 80), picked: true, key: [f.path, i] });
    });
    if (f.whole && !f.hunks.length) items.push({ label: f.path, description: '(whole file)', picked: true, key: [f.path, 0] });
  }
  const chosen = await vscode.window.showQuickPick(items, { canPickMany: true, placeHolder: 'Untick changes you don’t want. They’ll be staged in your project.' });
  if (!chosen || !chosen.length) return;
  const r = chosen.length === items.length ? await safe(() => call('merge', run.id)) : await safe(() => call('mergeHunks', run.id, chosen.map(c => c.key)));
  if (r) (r.ok ? vscode.window.showInformationMessage : vscode.window.showWarningMessage)(r.message);
}

async function message() {
  const st = await safe(() => call('state'));
  if (!st) return;
  const run = latestRun(st);
  if (!run || !['planning', 'running', 'checking', 'review', 'queued'].includes(run.state)) { vscode.window.showInformationMessage('Nothing is running right now.'); return; }
  const text = await vscode.window.showInputBox({ prompt: 'Every later step of the run will see this.' });
  if (text) await safe(() => call('say', run.id, text));
}

// Status bar + finished-run notifications, by polling state.
async function poll() {
  let st;
  try { st = await call('state'); } catch { status.text = '$(circle-slash) Lobe'; status.tooltip = 'Lobe isn’t running for this project. Start `lobe serve`.'; return; }
  const run = latestRun(st);
  if (!run) { status.text = '$(circuit-board) Lobe'; status.tooltip = 'Lobe is ready'; return; }
  const working = (run.steps || []).find(s => s.status === 'working');
  const label = { planning: 'planning', running: working ? `${working.id} on ${working.model}` : 'working', checking: 'checking', review: 'plan ready', queued: 'queued', done: 'done', failed: 'failed', stopped: 'stopped', merged: 'merged', discarded: 'discarded' }[run.state] || run.state;
  status.text = `$(circuit-board) Lobe: ${label}`;
  status.tooltip = run.task;
  const before = lastStates[run.id];
  lastStates[run.id] = run.state;
  const ended = ['done', 'failed', 'stopped'].includes(run.state);
  const news = (before && before !== run.state) || (!before && mine.has(run.id) && (ended || run.state === 'review'));
  if (ended) mine.delete(run.id);
  if (news) {
    if (run.state === 'review') {
      const a = await vscode.window.showInformationMessage('Lobe’s plan is ready for you to check.', 'Open the app');
      if (a) openApp();
    } else if (run.state === 'done' && run.mode === 'ask' && run.answer) {
      const doc = await vscode.workspace.openTextDocument({ language: 'markdown', content: `# ${run.task.split('\n')[0]}\n\n${run.answer}\n` });
      vscode.window.showTextDocument(doc, { preview: true, viewColumn: vscode.ViewColumn.Beside });
    } else if (['done', 'failed', 'stopped'].includes(run.state) && run.mode !== 'ask') {
      const a = await vscode.window.showInformationMessage(`Lobe ${run.state === 'done' ? 'finished' : run.state}: ${run.task.split('\n')[0].slice(0, 80)}`, 'Show changes', 'Merge');
      if (a === 'Show changes') showChanges();
      if (a === 'Merge') merge();
    }
  }
}

function openApp() {
  conn = conn || connection();
  if (!conn) { vscode.window.showErrorMessage('Lobe isn’t running for this project. Start it with `lobe serve`.'); return; }
  vscode.env.openExternal(vscode.Uri.parse(`${conn.url}/?t=${conn.token}`));
}

// Inline completion from a model Lobe already has in VRAM.
function completionProvider() {
  let timer = null;
  return {
    async provideInlineCompletionItems(doc, pos, _ctx, token) {
      if (!vscode.workspace.getConfiguration('lobe').get('autocomplete')) return [];
      const delay = vscode.workspace.getConfiguration('lobe').get('autocompleteDelay') || 300;
      await new Promise(res => { clearTimeout(timer); timer = setTimeout(res, delay); });
      if (token.isCancellationRequested) return [];
      const full = doc.getText();
      const off = doc.offsetAt(pos);
      let r;
      try { r = await call('complete', { prefix: full.slice(Math.max(0, off - 6000), off), suffix: full.slice(off, off + 2000), path: vscode.workspace.asRelativePath(doc.uri) }); } catch { return []; }
      if (token.isCancellationRequested || !r || !r.text) return [];
      return [new vscode.InlineCompletionItem(r.text, new vscode.Range(pos, pos))];
    },
  };
}

function activate(context) {
  status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  status.command = 'lobe.openApp';
  status.text = '$(circuit-board) Lobe';
  status.show();
  const reg = (id, fn) => context.subscriptions.push(vscode.commands.registerCommand(id, fn));
  reg('lobe.startTask', () => startTask({ withSelection: true }));
  reg('lobe.taskFromSelection', () => startTask({ withSelection: true, quick: true }));
  reg('lobe.askSelection', () => startTask({ withSelection: true, ask: true }));
  reg('lobe.showChanges', showChanges);
  reg('lobe.merge', merge);
  reg('lobe.message', message);
  reg('lobe.openApp', openApp);
  reg('lobe.reconnect', () => { conn = null; poll(); });
  context.subscriptions.push(vscode.languages.registerInlineCompletionItemProvider({ pattern: '**' }, completionProvider()));
  const t = setInterval(poll, 3000);
  context.subscriptions.push({ dispose: () => clearInterval(t) }, status);
  poll();
}

function deactivate() {}

module.exports = { activate, deactivate };
