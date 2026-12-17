// The Ocadox sidebar: chat with Ocadox in VS Code, watch each step and which
// local model the brain picked for it, then review, merge or drop the
// changes. Type / for commands (/image, /music, your own) and @ for files.
// Workers are listed underneath. Plain JavaScript, no build step.
'use strict';
const vscode = require('vscode');

const ACTIVE = ['planning', 'running', 'checking', 'review', 'queued'];

class ChatView {
  constructor(ctx, api) {
    this.ctx = ctx;
    this.api = api; // { call, startReview, showChanges, mine }
    this.view = null;
    this.runIds = []; // runs started from this chat, oldest first
    this.files = null;
  }

  resolveWebviewView(view) {
    this.view = view;
    view.webview.options = { enableScripts: true };
    view.webview.html = this.html(view.webview);
    view.webview.onDidReceiveMessage(m => this.onMessage(m).catch(e => this.post({ type: 'error', text: e.message })));
    view.onDidChangeVisibility(() => view.visible && this.refresh());
    this.refresh();
  }

  post(m) {
    if (this.view) this.view.webview.postMessage(m);
  }

  async refresh() {
    if (!this.view) return;
    let st;
    try { st = await this.api.call('state'); } catch (e) { this.post({ type: 'offline', text: e.message }); return; }
    const runs = (st.runs || []).filter(r => this.runIds.includes(r.id));
    const ws = await this.api.call('workers').catch(() => ({ workers: [] }));
    this.post({ type: 'state', runs, workers: ws.workers || [], workspace: st.workspace });
  }

  async onMessage(m) {
    const call = this.api.call;
    switch (m.type) {
      case 'ready':
        this.refresh();
        this.post({ type: 'commands', commands: await call('commands').catch(() => []) });
        break;
      case 'files': {
        if (!this.files) {
          const uris = await vscode.workspace.findFiles('**/*', '{**/node_modules/**,**/target/**,**/.git/**,**/.ocadox/**,**/dist/**}', 4000);
          this.files = uris.map(u => vscode.workspace.asRelativePath(u)).sort();
        }
        const q = String(m.query || '').toLowerCase();
        this.post({ type: 'files', files: this.files.filter(f => f.toLowerCase().includes(q)).slice(0, 12) });
        break;
      }
      case 'send': {
        let text = String(m.text || '').trim();
        if (!text) return;
        // @path mentions: point the task at those files.
        const mentioned = [...text.matchAll(/(^|\s)@([\w./\\-]+\.\w+)/g)].map(x => x[2]);
        if (mentioned.length) text += `\n\nFiles I pointed to: ${mentioned.join(', ')}.`;
        const editor = vscode.window.activeTextEditor;
        if (m.selection && editor && !editor.selection.isEmpty) {
          const rel = vscode.workspace.asRelativePath(editor.document.uri);
          const s = editor.selection;
          text += `\n\nThe selected code in ${rel}, lines ${s.start.line + 1}-${s.end.line + 1}:\n\`\`\`${editor.document.languageId}\n${editor.document.getText(s)}\n\`\`\``;
        }
        const last = this.runIds.length ? (await call('state')).runs.find(r => r.id === this.runIds[this.runIds.length - 1]) : null;
        const follow = m.mode === 'build' && last && last.mode === 'build' && last.state === 'done';
        const worker = /^@(\w[\w-]*)\s/.exec(text);
        let r;
        if (worker && (await call('workers')).workers.some(w => w.name === worker[1].toLowerCase())) r = await call('workerAsk', worker[1], text.slice(worker[0].length), false);
        else if (follow) r = await call('followUp', last.id, text);
        else r = await call('startRun', text, { mode: m.mode });
        this.runIds.push(r.runId);
        this.api.mine.add(r.runId);
        this.refresh();
        break;
      }
      case 'merge': {
        const r = await call('merge', m.id);
        vscode.window[r.ok ? 'showInformationMessage' : 'showWarningMessage'](r.message || 'Merged.');
        this.refresh();
        break;
      }
      case 'discard':
        await call('discard', m.id);
        this.refresh();
        break;
      case 'review':
        this.api.startReview();
        break;
      case 'changes':
        this.api.showChanges();
        break;
      case 'stop':
        await call('stopRun', m.id);
        this.refresh();
        break;
      case 'workerJob': {
        const task = await vscode.window.showInputBox({ prompt: `What should ${m.name} do in this project?` });
        if (!task) return;
        const r = await call('workerAsk', m.name, task, false);
        this.runIds.push(r.runId);
        this.api.mine.add(r.runId);
        this.refresh();
        break;
      }
      case 'workerTeach': {
        const note = await vscode.window.showInputBox({ prompt: `What should ${m.name} remember?`, placeHolder: 'e.g. Save sound effects under audio/sfx/' });
        if (!note) return;
        await call('workerTeach', m.name, note);
        vscode.window.showInformationMessage(`${m.name} will remember that.`);
        this.refresh();
        break;
      }
      case 'workerNew': {
        const r = await call('workers');
        const pick = await vscode.window.showQuickPick(r.templates.map(t => ({ label: t.name, description: t.role })), { placeHolder: 'What kind of worker?' });
        if (!pick) return;
        const name = await vscode.window.showInputBox({ prompt: 'Their name', placeHolder: 'ada' });
        if (!name) return;
        await call('workerNew', name, pick.label);
        this.refresh();
        break;
      }
      case 'open':
        vscode.commands.executeCommand('ocadox.openApp');
        break;
    }
  }

  html(webview) {
    const nonce = Math.random().toString(36).slice(2) + Math.random().toString(36).slice(2);
    return `<!doctype html><html><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-${nonce}';">
<style>
body{font-family:var(--vscode-font-family);font-size:var(--vscode-font-size);color:var(--vscode-foreground);padding:0 8px 8px;display:flex;flex-direction:column;height:100vh;box-sizing:border-box;margin:0}
#log{flex:1;overflow-y:auto;padding:8px 0;display:flex;flex-direction:column;gap:10px}
.you{align-self:flex-end;background:var(--vscode-input-background);border:1px solid var(--vscode-input-border,transparent);padding:6px 8px;border-radius:6px;max-width:90%;white-space:pre-wrap;overflow-wrap:anywhere}
.run{border-left:2px solid var(--vscode-focusBorder);padding-left:8px}
.run.done{border-color:var(--vscode-testing-iconPassed,#3fb950)}.run.failed,.run.stopped{border-color:var(--vscode-errorForeground)}
.steps{list-style:none;margin:4px 0;padding:0;font-size:12px;color:var(--vscode-descriptionForeground)}
.steps li{display:flex;gap:6px;align-items:baseline}
.steps .model{color:var(--vscode-foreground)}
.dot{width:7px;height:7px;border-radius:50%;background:var(--vscode-descriptionForeground);flex:none;align-self:center}
.dot.working{background:var(--vscode-charts-orange,#d18616)}.dot.done{background:var(--vscode-testing-iconPassed,#3fb950)}.dot.failed{background:var(--vscode-errorForeground)}
.answer{white-space:pre-wrap;overflow-wrap:anywhere}
.answer pre,code{font-family:var(--vscode-editor-font-family);font-size:12px}
.answer pre{background:var(--vscode-textCodeBlock-background);padding:6px;overflow-x:auto}
.acts{display:flex;flex-wrap:wrap;gap:4px;margin-top:6px}
button{background:var(--vscode-button-secondaryBackground);color:var(--vscode-button-secondaryForeground);border:0;padding:3px 8px;border-radius:2px;cursor:pointer;font:inherit}
button:hover{background:var(--vscode-button-secondaryHoverBackground)}
button.main{background:var(--vscode-button-background);color:var(--vscode-button-foreground)}
.muted{color:var(--vscode-descriptionForeground);font-size:12px}
.err{color:var(--vscode-errorForeground)}
form{position:relative;display:flex;flex-direction:column;gap:6px;border-top:1px solid var(--vscode-panel-border);padding-top:8px}
textarea{background:var(--vscode-input-background);color:var(--vscode-input-foreground);border:1px solid var(--vscode-input-border,transparent);font:inherit;resize:vertical;min-height:48px;padding:4px 6px}
textarea:focus{outline:1px solid var(--vscode-focusBorder)}
.row{display:flex;gap:6px;align-items:center;flex-wrap:wrap}
.row label{display:flex;gap:4px;align-items:center}
#pop{position:absolute;bottom:100%;left:0;right:0;background:var(--vscode-editorSuggestWidget-background);border:1px solid var(--vscode-editorSuggestWidget-border);list-style:none;margin:0 0 4px;padding:2px 0;max-height:220px;overflow-y:auto;z-index:2}
#pop li{padding:3px 8px;cursor:pointer;display:flex;gap:8px}
#pop li[aria-selected=true]{background:var(--vscode-editorSuggestWidget-selectedBackground);color:var(--vscode-editorSuggestWidget-selectedForeground)}
#pop .d{color:var(--vscode-descriptionForeground);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
details{border-top:1px solid var(--vscode-panel-border);padding-top:6px;margin-top:6px}
summary{cursor:pointer;color:var(--vscode-descriptionForeground)}
.worker{display:flex;flex-direction:column;gap:2px;padding:4px 0}
.item{display:flex;flex-direction:column;gap:4px}
</style></head><body>
<div id="log" aria-live="polite"><p class="muted" id="hello">Ask about this project, or switch to Do and say what to change. Ocadox runs it on your own models and shows which one did each part. Type / for commands and @ for files.</p></div>
<form id="f">
  <ul id="pop" role="listbox" hidden></ul>
  <textarea id="t" placeholder="Ask about this project" aria-label="Message to Ocadox"></textarea>
  <div class="row">
    <label><input type="radio" name="m" value="ask" checked>Ask</label>
    <label><input type="radio" name="m" value="build">Do</label>
    <label title="Include the code selected in the editor"><input type="checkbox" id="sel" checked>Selection</label>
    <span style="flex:1"></span>
    <button class="main" id="go">Send</button>
  </div>
</form>
<details id="wk"><summary>Workers</summary><div id="workers"></div><button type="button" id="hire">Hire a worker</button></details>
<script nonce="${nonce}">
const vscode = acquireVsCodeApi();
const $ = id => document.getElementById(id);
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'})[c]);
const WHAT = {plan:'planning',code:'coding',reason:'thinking',write:'writing',fast:'quick work',vision:'looking',review:'review'};
let commands = [], pop = [], popSel = 0, popKind = null;
const mode = () => document.querySelector('input[name=m]:checked').value;
function rich(t){ return esc(t).replace(/\`\`\`[\\w-]*\\n?([\\s\\S]*?)\`\`\`/g,(_,c)=>'<pre>'+c+'</pre>').replace(/\`([^\`]+)\`/g,'<code>$1</code>'); }
function runHtml(r){
  const steps = (r.steps||[]).map(s => '<li><span class="dot '+esc(s.status)+'"></span><span>'+esc(WHAT[s.kind]||s.kind)+'</span><span class="model">'+esc(s.model||'')+'</span></li>').join('');
  let body = '<div class="you">'+esc(r.task.split('\\n\\nFiles I pointed to')[0].split('\\n\\nThe selected code')[0])+'</div><div class="run '+esc(r.state)+'"><div class="muted">'+esc(r.agent ? '@'+r.agent+' · ' : '')+esc(r.state)+'</div><ul class="steps">'+steps+'</ul>';
  if (r.mode === 'ask' && r.answer) body += '<div class="answer">'+rich(r.answer)+'</div>';
  if (r.error && !['done'].includes(r.state)) body += '<div class="err">'+esc(r.error)+'</div>';
  const acts = [];
  if (${JSON.stringify(ACTIVE)}.includes(r.state)) acts.push('<button data-a="stop" data-id="'+esc(r.id)+'">Stop</button>');
  if (r.mode === 'build' && r.state === 'done') acts.push('<button class="main" data-a="review">Review in editor</button>','<button data-a="changes">Show changes</button>','<button data-a="merge" data-id="'+esc(r.id)+'">Merge</button>','<button data-a="discard" data-id="'+esc(r.id)+'">Drop it</button>');
  if (r.state === 'merged') body += '<div class="muted">Merged into your project.</div>';
  if (r.state === 'discarded') body += '<div class="muted">Dropped.</div>';
  return body + (acts.length ? '<div class="acts">'+acts.join('')+'</div>' : '') + '</div>';
}
window.addEventListener('message', ev => {
  const m = ev.data;
  if (m.type === 'state') {
    $('hello').hidden = !!m.runs.length;
    const at = $('log').scrollTop + $('log').clientHeight >= $('log').scrollHeight - 20;
    [...$('log').querySelectorAll('.item')].forEach(x => x.remove());
    for (const r of m.runs) { const d = document.createElement('div'); d.className = 'item'; d.innerHTML = runHtml(r); $('log').appendChild(d); }
    if (at) $('log').scrollTop = $('log').scrollHeight;
    $('workers').innerHTML = m.workers.length ? m.workers.map(w => '<div class="worker"><b>@'+esc(w.name)+'</b><span class="muted">'+esc(w.role)+' · '+w.memory+' notes</span><div class="acts"><button data-w="workerJob" data-n="'+esc(w.name)+'">Give a job</button><button data-w="workerTeach" data-n="'+esc(w.name)+'">Teach</button></div></div>').join('') : '<p class="muted">No workers yet.</p>';
  } else if (m.type === 'commands') { commands = m.commands; }
  else if (m.type === 'files') { showPop(m.files.map(f => ({ label: '@'+f, insert: '@'+f+' ' })), 'file'); }
  else if (m.type === 'offline') { $('hello').hidden = false; $('hello').innerHTML = '<span class="err">'+esc(m.text)+'</span>'; }
  else if (m.type === 'error') { const p = document.createElement('p'); p.className = 'err item-err'; p.textContent = m.text; $('log').appendChild(p); }
});
function showPop(items, kind){
  pop = items; popSel = 0; popKind = kind;
  $('pop').hidden = !items.length;
  $('pop').innerHTML = items.map((x,i) => '<li role="option" data-i="'+i+'" aria-selected="'+(i===0)+'"><b>'+esc(x.label)+'</b><span class="d">'+esc(x.desc||'')+'</span></li>').join('');
}
function token(){ const t = $('t'); const before = t.value.slice(0, t.selectionStart); const m = /(^|\\s)([\\/@][^\\s]*)$/.exec(before); return m ? { word: m[2], start: before.length - m[2].length } : null; }
$('t').addEventListener('input', () => {
  const k = token();
  if (!k) return showPop([], null);
  if (k.word[0] === '/' && k.start === 0) showPop(commands.filter(c => c.name.startsWith(k.word.slice(1).toLowerCase())).slice(0,12).map(c => ({ label: '/'+c.name, desc: c.summary, insert: '/'+c.name+' ' })), 'cmd');
  else if (k.word[0] === '@') vscode.postMessage({ type: 'files', query: k.word.slice(1) });
  else showPop([], null);
});
function choose(i){
  const k = token(), x = pop[i]; if (!k || !x) return;
  const t = $('t'); t.value = t.value.slice(0, k.start) + x.insert + t.value.slice(t.selectionStart);
  t.focus(); showPop([], null);
  if (popKind === 'cmd' || x.insert.startsWith('/')) { document.querySelector('input[value=build]').checked = true; }
}
$('pop').addEventListener('mousedown', e => { const li = e.target.closest('li'); if (li) { e.preventDefault(); choose(+li.dataset.i); } });
$('t').addEventListener('keydown', e => {
  if (!$('pop').hidden && pop.length) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); popSel = (popSel + (e.key === 'ArrowDown' ? 1 : pop.length - 1)) % pop.length; [...$('pop').children].forEach((li,i) => li.setAttribute('aria-selected', i === popSel)); return; }
    if (e.key === 'Enter' || e.key === 'Tab') { e.preventDefault(); choose(popSel); return; }
    if (e.key === 'Escape') { showPop([], null); return; }
  }
  if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); $('f').requestSubmit(); }
});
document.querySelectorAll('input[name=m]').forEach(r => r.addEventListener('change', () => { $('t').placeholder = mode() === 'ask' ? 'Ask about this project' : 'What should Ocadox do? / for commands, @ for files or a worker'; }));
$('f').addEventListener('submit', e => { e.preventDefault(); const text = $('t').value.trim(); if (!text) return; const m = text.startsWith('/') && mode() === 'ask' ? 'build' : mode(); vscode.postMessage({ type: 'send', text, mode: m, selection: $('sel').checked }); $('t').value = ''; showPop([], null); });
document.body.addEventListener('click', e => {
  const a = e.target.closest('[data-a]'); if (a) vscode.postMessage({ type: a.dataset.a, id: a.dataset.id });
  const w = e.target.closest('[data-w]'); if (w) vscode.postMessage({ type: w.dataset.w, name: w.dataset.n });
});
$('hire').addEventListener('click', () => vscode.postMessage({ type: 'workerNew' }));
vscode.postMessage({ type: 'ready' });
</script></body></html>`;
  }
}

// "Fix with Ocadox" on errors and warnings.
const fixProvider = {
  provideCodeActions(doc, range, ctx) {
    const probs = ctx.diagnostics.filter(d => d.severity <= vscode.DiagnosticSeverity.Warning);
    if (!probs.length) return [];
    const one = new vscode.CodeAction('Fix with Ocadox', vscode.CodeActionKind.QuickFix);
    one.command = { command: 'ocadox.fixProblems', title: 'Fix with Ocadox', arguments: [doc.uri, probs] };
    one.diagnostics = probs;
    const all = new vscode.CodeAction('Fix all problems in this file with Ocadox', vscode.CodeActionKind.QuickFix);
    all.command = { command: 'ocadox.fixProblems', title: 'Fix all with Ocadox', arguments: [doc.uri, null] };
    return [one, all];
  },
};

function problemsTask(uri, diags) {
  const doc = vscode.workspace.textDocuments.find(d => d.uri.toString() === uri.toString());
  const rel = vscode.workspace.asRelativePath(uri);
  const list = (diags || vscode.languages.getDiagnostics(uri).filter(d => d.severity <= vscode.DiagnosticSeverity.Warning)).slice(0, 20);
  const lines = list.map(d => {
    const at = d.range.start.line;
    const code = doc ? doc.getText(new vscode.Range(Math.max(0, at - 3), 0, Math.min(doc.lineCount - 1, at + 3), 1000)) : '';
    return `- ${rel}:${at + 1}: ${d.message}${d.source ? ` (${d.source})` : ''}${code ? `\n\`\`\`\n${code}\n\`\`\`` : ''}`;
  });
  return `Fix ${list.length === 1 ? 'this problem' : 'these problems'} that VS Code reports in ${rel}, without changing anything else:\n\n${lines.join('\n')}`;
}

module.exports = { ChatView, fixProvider, problemsTask };
