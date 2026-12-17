// Ocadox for VS Code. Talks to the Ocadox app (or `ocadox serve`) open on the same project.
// Plain JavaScript and the VS Code API only: no build step, no dependencies.
'use strict';
const vscode = require('vscode');
const fs = require('fs');
const path = require('path');
const { ChatView, fixProvider, problemsTask } = require('./sidebar');
let chat = null;

let status;
let lastStates = {};
// Runs started from here: tell the person when they end, even if it happens between two polls.
const mine = new Set();
let conn = null;

function root() {
  const f = vscode.workspace.workspaceFolders;
  return f && f.length ? f[0].uri.fsPath : null;
}

// Where is Ocadox? Settings first, then .ocadox/serve.json written by the app or `ocadox serve`.
function connection() {
  const cfg = vscode.workspace.getConfiguration('ocadox');
  if (cfg.get('url') && cfg.get('token')) return { url: cfg.get('url').replace(/\/$/, ''), token: cfg.get('token') };
  const r = root();
  if (!r) return null;
  try {
    const j = JSON.parse(fs.readFileSync(path.join(r, '.ocadox', 'serve.json'), 'utf8'));
    return { url: j.url, token: j.token };
  } catch {
    return null;
  }
}

async function call(method, ...args) {
  conn = conn || connection();
  if (!conn) throw new Error('Ocadox isn’t open on this project. Open the Ocadox app on this folder, or run `ocadox serve` in it.');
  let res;
  try {
    res = await fetch(`${conn.url}/api/${method}`, { method: 'POST', headers: { 'content-type': 'application/json', 'x-ocadox-token': conn.token }, body: JSON.stringify(args) });
  } catch {
    conn = null;
    throw new Error('Couldn’t reach Ocadox. Is the Ocadox app (or `ocadox serve`) still open on this project?');
  }
  if (res.status === 401) { conn = null; throw new Error('Ocadox was restarted. Run “Ocadox: Reconnect”.'); }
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
    prompt: opts.ask ? 'What do you want to know?' : 'What should Ocadox build? Start with / for a command, like /tests.',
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
    ], { placeHolder: 'How should Ocadox handle it?' });
    if (!pick) return;
    mode = pick.mode; review = !!pick.review;
  }
  const task = text + (opts.withSelection ? selectionContext(editor) : '');
  const r = await safe(() => call('startRun', task, { mode, review }));
  if (r) {
    mine.add(r.runId);
    vscode.window.setStatusBarMessage(`Ocadox started: ${text.slice(0, 60)}`, 4000);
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
  await vscode.commands.executeCommand('vscode.diff', leftUri, right, `${pick.f.path}: your project ↔ Ocadox`);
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
  try { st = await call('state'); } catch { status.text = '$(circle-slash) Ocadox'; status.tooltip = 'Ocadox isn’t open on this project. Open the Ocadox app on this folder, or run `ocadox serve`.'; if (chat) chat.refresh(); return; }
  if (chat) chat.refresh();
  const run = latestRun(st);
  if (!run) { status.text = '$(circuit-board) Ocadox'; status.tooltip = 'Ocadox is ready'; return; }
  const working = (run.steps || []).find(s => s.status === 'working');
  const label = { planning: 'planning', running: working ? `${working.id} on ${working.model}` : 'working', checking: 'checking', review: 'plan ready', queued: 'queued', done: 'done', failed: 'failed', stopped: 'stopped', merged: 'merged', discarded: 'discarded' }[run.state] || run.state;
  status.text = `$(circuit-board) Ocadox: ${label}`;
  status.tooltip = run.task;
  const before = lastStates[run.id];
  lastStates[run.id] = run.state;
  const ended = ['done', 'failed', 'stopped'].includes(run.state);
  const news = (before && before !== run.state) || (!before && mine.has(run.id) && (ended || run.state === 'review'));
  if (ended) mine.delete(run.id);
  if (news) {
    if (run.state === 'review') {
      const a = await vscode.window.showInformationMessage('Ocadox’s plan is ready for you to check.', 'Open the app');
      if (a) openApp();
    } else if (run.state === 'done' && run.mode === 'ask' && run.answer) {
      const doc = await vscode.workspace.openTextDocument({ language: 'markdown', content: `# ${run.task.split('\n')[0]}\n\n${run.answer}\n` });
      vscode.window.showTextDocument(doc, { preview: true, viewColumn: vscode.ViewColumn.Beside });
    } else if (['done', 'failed', 'stopped'].includes(run.state) && run.mode !== 'ask') {
      const a = await vscode.window.showInformationMessage(`Ocadox ${run.state === 'done' ? 'finished' : run.state}: ${run.task.split('\n')[0].slice(0, 80)}`, 'Review in editor', 'Show changes', 'Merge');
      if (a === 'Review in editor') startReview();
      if (a === 'Show changes') showChanges();
      if (a === 'Merge') merge();
    }
  }
}

// ---- Review in the editor ------------------------------------------------------------
// Each change from the run shows above the lines it replaces, with Accept and
// Reject. Accepting stages just that change in your project; the run stays open.
const review = {
  runId: null,
  files: [],              // [{path, hunks: [{index, oldStart, oldCount, newCount, text}]}]
  done: new Map(),        // "path#i" -> 'accepted' | 'rejected'
  changed: new vscode.EventEmitter(),
};
const removedLines = vscode.window.createTextEditorDecorationType({
  backgroundColor: new vscode.ThemeColor('diffEditor.removedLineBackground'),
  isWholeLine: true,
  overviewRulerColor: new vscode.ThemeColor('editorOverviewRuler.deletedForeground'),
  overviewRulerLane: vscode.OverviewRulerLane.Left,
});
const insertMark = vscode.window.createTextEditorDecorationType({
  after: { color: new vscode.ThemeColor('editorCodeLens.foreground'), margin: '0 0 0 2em' },
});

function parseHunk(text, index) {
  const m = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(text);
  if (!m) return null;
  return { index, oldStart: +m[1], oldCount: m[2] === undefined ? 1 : +m[2], newCount: m[4] === undefined ? 1 : +m[4], text };
}

function key(p, i) { return `${p}#${i}`; }

// Where a hunk sits in the file now: earlier accepted hunks shift it.
function placed(file, h) {
  let shift = 0;
  for (const o of file.hunks) {
    if (o.index < h.index && review.done.get(key(file.path, o.index)) === 'accepted') shift += o.newCount - o.oldCount;
  }
  const start = Math.max(0, h.oldStart - 1 + shift);
  return { start, end: start + Math.max(0, h.oldCount - 1), pureInsert: h.oldCount === 0 };
}

function fileFor(doc) {
  const r = root();
  if (!r || !review.runId) return null;
  const rel = path.relative(r, doc.uri.fsPath).split(path.sep).join('/');
  return review.files.find(f => f.path === rel) || null;
}

function pending(file) {
  return file.hunks.filter(h => !review.done.has(key(file.path, h.index)));
}

async function startReview() {
  const st = await safe(() => call('state'));
  if (!st) return;
  const run = latestRun(st);
  if (!run || run.mode === 'ask' || ['merged', 'discarded'].includes(run.state)) { vscode.window.showInformationMessage('No run with changes to review.'); return; }
  const files = await safe(() => call('hunks', run.id));
  if (!files) return;
  review.runId = run.id;
  review.done = new Map();
  review.files = files.filter(f => !f.whole && f.hunks.length).map(f => ({ path: f.path, hunks: f.hunks.map(parseHunk).filter(Boolean) }));
  const whole = files.filter(f => f.whole || !f.hunks.length).map(f => f.path);
  refreshReview();
  if (!review.files.length && !whole.length) { vscode.window.showInformationMessage('This run hasn’t changed anything.'); return; }
  const n = review.files.reduce((a, f) => a + f.hunks.length, 0);
  const pick = await vscode.window.showQuickPick(
    [...review.files.map(f => ({ label: f.path, description: `${f.hunks.length} change${f.hunks.length === 1 ? '' : 's'}`, path: f.path })),
     ...whole.map(p => ({ label: p, description: 'new or deleted file: use “Merge” for these', path: null }))],
    { placeHolder: `${n} change${n === 1 ? '' : 's'} to review. Open a file; Accept or Reject shows above each change.` });
  if (pick && pick.path) {
    const doc = await vscode.workspace.openTextDocument(path.join(root(), pick.path));
    const ed = await vscode.window.showTextDocument(doc);
    const f = review.files.find(x => x.path === pick.path);
    const first = f && pending(f)[0];
    if (first) { const p = placed(f, first); ed.revealRange(new vscode.Range(p.start, 0, p.start, 0), vscode.TextEditorRevealType.InCenter); }
  }
}

async function decide(filePath, index, verdict) {
  if (verdict === 'accepted') {
    const r = await safe(() => call('acceptHunks', review.runId, [[filePath, index]]));
    if (!r) return;
    if (!r.ok) { vscode.window.showWarningMessage(r.message); return; }
  }
  review.done.set(key(filePath, index), verdict);
  refreshReview();
  const left = review.files.reduce((a, f) => a + pending(f).length, 0);
  if (!left) vscode.window.showInformationMessage('All changes reviewed. Accepted ones are staged in your project.');
}

async function decideFile(filePath, verdict) {
  const f = review.files.find(x => x.path === filePath);
  if (!f) return;
  const todo = pending(f);
  if (verdict === 'accepted' && todo.length) {
    const r = await safe(() => call('acceptHunks', review.runId, todo.map(h => [filePath, h.index])));
    if (!r) return;
    if (!r.ok) { vscode.window.showWarningMessage(r.message); return; }
  }
  todo.forEach(h => review.done.set(key(filePath, h.index), verdict));
  refreshReview();
}

function refreshReview() {
  review.changed.fire();
  for (const ed of vscode.window.visibleTextEditors) decorate(ed);
}

function decorate(ed) {
  const f = fileFor(ed.document);
  if (!f) { ed.setDecorations(removedLines, []); ed.setDecorations(insertMark, []); return; }
  const removed = [], inserts = [];
  for (const h of pending(f)) {
    const p = placed(f, h);
    const adds = h.text.split('\n').filter(l => l.startsWith('+')).length;
    if (!p.pureInsert && h.oldCount > 0) removed.push(new vscode.Range(p.start, 0, p.end, 0));
    const line = p.pureInsert ? Math.max(0, p.start) : p.end;
    if (line < ed.document.lineCount) inserts.push({ range: new vscode.Range(line, 0, line, 0), renderOptions: { after: { contentText: adds ? `  Ocadox adds ${adds} line${adds === 1 ? '' : 's'} here (hover to see)` : '  Ocadox removes these lines' } } });
  }
  ed.setDecorations(removedLines, removed);
  ed.setDecorations(insertMark, inserts);
}

const lensProvider = {
  onDidChangeCodeLenses: review.changed.event,
  provideCodeLenses(doc) {
    const f = fileFor(doc);
    if (!f) return [];
    const todo = pending(f);
    if (!todo.length) return [];
    const lenses = [];
    const top = new vscode.Range(0, 0, 0, 0);
    if (todo.length > 1) {
      lenses.push(new vscode.CodeLens(top, { title: `Ocadox: accept all ${todo.length} changes in this file`, command: 'ocadox.acceptFile', arguments: [f.path] }));
      lenses.push(new vscode.CodeLens(top, { title: 'Reject all', command: 'ocadox.rejectFile', arguments: [f.path] }));
    }
    for (const h of todo) {
      const p = placed(f, h);
      const at = new vscode.Range(Math.min(p.start, doc.lineCount - 1), 0, Math.min(p.start, doc.lineCount - 1), 0);
      lenses.push(new vscode.CodeLens(at, { title: '✓ Accept', tooltip: 'Stage this change in your project', command: 'ocadox.acceptHunk', arguments: [f.path, h.index] }));
      lenses.push(new vscode.CodeLens(at, { title: '✗ Reject', tooltip: 'Leave this line as it is', command: 'ocadox.rejectHunk', arguments: [f.path, h.index] }));
    }
    return lenses;
  },
};

const hoverProvider = {
  provideHover(doc, pos) {
    const f = fileFor(doc);
    if (!f) return null;
    for (const h of pending(f)) {
      const p = placed(f, h);
      if (pos.line >= p.start - 1 && pos.line <= p.end + 1) {
        const body = h.text.split('\n').slice(1).join('\n');
        const md = new vscode.MarkdownString(`**Ocadox's change**\n\n\`\`\`diff\n${body}\n\`\`\``);
        return new vscode.Hover(md);
      }
    }
    return null;
  },
};

function openApp() {
  conn = conn || connection();
  if (!conn) { vscode.window.showErrorMessage('Ocadox isn’t open on this project. Open the Ocadox app on this folder, or run `ocadox serve` in it.'); return; }
  vscode.env.openExternal(vscode.Uri.parse(`${conn.url}/?t=${conn.token}`));
}

// Inline completion from a model Ocadox already has in VRAM.
function completionProvider() {
  let timer = null;
  return {
    async provideInlineCompletionItems(doc, pos, _ctx, token) {
      if (!vscode.workspace.getConfiguration('ocadox').get('autocomplete')) return [];
      const delay = vscode.workspace.getConfiguration('ocadox').get('autocompleteDelay') || 300;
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
  status.command = 'ocadox.openApp';
  status.text = '$(circuit-board) Ocadox';
  status.show();
  const reg = (id, fn) => context.subscriptions.push(vscode.commands.registerCommand(id, fn));
  reg('ocadox.startTask', () => startTask({ withSelection: true }));
  reg('ocadox.taskFromSelection', () => startTask({ withSelection: true, quick: true }));
  reg('ocadox.askSelection', () => startTask({ withSelection: true, ask: true }));
  reg('ocadox.showChanges', showChanges);
  reg('ocadox.merge', merge);
  reg('ocadox.message', message);
  reg('ocadox.openApp', openApp);
  reg('ocadox.reconnect', () => { conn = null; poll(); });
  reg('ocadox.reviewInline', startReview);
  reg('ocadox.acceptHunk', (p, i) => decide(p, i, 'accepted'));
  reg('ocadox.rejectHunk', (p, i) => decide(p, i, 'rejected'));
  reg('ocadox.acceptFile', p => decideFile(p, 'accepted'));
  reg('ocadox.rejectFile', p => decideFile(p, 'rejected'));
  chat = new ChatView(context, { call, startReview, showChanges, mine });
  context.subscriptions.push(vscode.window.registerWebviewViewProvider('ocadox.chat', chat, { webviewOptions: { retainContextWhenHidden: true } }));
  reg('ocadox.focusChat', () => vscode.commands.executeCommand('ocadox.chat.focus'));
  reg('ocadox.fixProblems', async (uri, diags) => {
    const u = uri || (vscode.window.activeTextEditor && vscode.window.activeTextEditor.document.uri);
    if (!u) return;
    const r = await safe(() => call('startRun', problemsTask(u, diags), { mode: 'build' }));
    if (r) {
      mine.add(r.runId);
      if (chat) { chat.runIds.push(r.runId); vscode.commands.executeCommand('ocadox.chat.focus'); chat.refresh(); }
      vscode.window.setStatusBarMessage('Ocadox is fixing it', 4000);
    }
  });
  context.subscriptions.push(vscode.languages.registerCodeActionsProvider({ scheme: 'file' }, fixProvider, { providedCodeActionKinds: [vscode.CodeActionKind.QuickFix] }));
  reg('ocadox.endReview', () => { review.runId = null; review.files = []; refreshReview(); });
  context.subscriptions.push(
    vscode.languages.registerCodeLensProvider({ scheme: 'file' }, lensProvider),
    vscode.languages.registerHoverProvider({ scheme: 'file' }, hoverProvider),
    vscode.window.onDidChangeVisibleTextEditors(eds => eds.forEach(decorate)),
    removedLines, insertMark,
  );
  context.subscriptions.push(vscode.languages.registerInlineCompletionItemProvider({ pattern: '**' }, completionProvider()));
  const t = setInterval(poll, 2000);
  context.subscriptions.push({ dispose: () => clearInterval(t) }, status);
  poll();
}

function deactivate() {}

module.exports = { activate, deactivate };
