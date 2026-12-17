// The corner chat: a bubble in the corner of the screen that opens into a
// small chat with Ocadox. Ask questions about the project, or have it do
// something (it works quietly in its own copy and shows what changed).
// Follow-ups continue the last job until you merge or drop it.
(function () {
  'use strict';
  const $ = id => document.getElementById(id);
  const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
  const WHAT = { plan: 'planning', code: 'coding', reason: 'thinking it through', write: 'writing', fast: 'quick work', vision: 'looking', read: 'reading the web', voice: 'the voice', music: 'the music', sound: 'the sound' };
  const S = { open: false, last: null, busy: null, brains: new Set() };

  // A reply's text, with ``` code blocks kept as code.
  function rich(text) {
    return esc(text).replace(/```[\w-]*\n?([\s\S]*?)```/g, (_, code) => `<pre>${code}</pre>`);
  }

  function say(cls, html) {
    const empty = $('log').querySelector('.empty');
    if (empty) empty.remove();
    const li = document.createElement('li');
    li.className = cls;
    li.innerHTML = html;
    $('log').appendChild(li);
    $('log').scrollTop = $('log').scrollHeight;
    return li;
  }

  function working(on) {
    document.body.classList.toggle('working', on);
    $('send').disabled = on;
  }

  async function setOpen(open) {
    S.open = open;
    if (Ocadox.isDesktop) await Ocadox.miniOpen(open).catch(() => {});
    $('bubble').hidden = open;
    $('panel').hidden = !open;
    if (open) {
      $('badge').hidden = true;
      $('text').focus();
    }
  }

  function mode() {
    return document.querySelector('input[name="mode"]:checked').value;
  }

  // Follow up the last job while its changes are still waiting for you.
  function followable() {
    return S.last && S.last.mode === 'build' && S.last.state === 'done';
  }

  async function send(text) {
    const m = mode();
    say('you', esc(text));
    S.brains.clear();
    working(true);
    try {
      const r = followable() && m === 'build'
        ? await Ocadox.call('followUp', S.last.id, text)
        : await Ocadox.call('startRun', text, { mode: m, quiet: true });
      S.busy = { id: r.runId, mode: m };
      S.last = { id: r.runId, mode: m, state: 'running' };
    } catch (e) {
      working(false);
      say('ocadox fail', esc(e.message));
    }
  }

  function finished(e) {
    if (!S.busy || e.runId !== S.busy.id) return;
    const m = S.busy.mode;
    S.busy = null;
    S.last.state = e.state;
    working(false);
    if (!S.open) $('badge').hidden = false;
    if (m === 'ask') {
      if (e.state !== 'done') say('ocadox fail', esc(e.error || 'Ocadox couldn’t answer that. Open Ocadox to see why.'));
      return;
    }
    if (e.state !== 'done') {
      say('ocadox fail', `Didn’t finish.${e.error ? ' ' + esc(e.error) : ''}`);
      return;
    }
    if (!e.files) {
      say('ocadox', 'Done. Nothing in the project changed.');
      return;
    }
    const checks = e.checked ? ' Checks passed.' : ' No checks were run.';
    const li = say('ocadox', `Done: changed ${e.files} file${e.files === 1 ? '' : 's'} (+${e.added} −${e.removed}).${checks} Send another message to keep going, or:
<div class="acts"><button type="button" data-act="merge">Merge</button><button type="button" data-act="discard">Drop it</button><button type="button" data-act="look">See the changes</button></div>`);
    li.dataset.run = e.runId;
  }

  function onEvent(e) {
    switch (e.type) {
      case 'route':
        // Which local model the brain picked for each part.
        if (S.busy && e.runId === S.busy.id && e.model) {
          const what = WHAT[e.kind] || 'this';
          const key = e.model + what;
          if (!S.brains.has(key)) {
            S.brains.add(key);
            say('brain', `${esc(e.model)} for ${what}`);
          }
        }
        break;
      case 'answer':
        if (S.busy && e.runId === S.busy.id) say('ocadox', rich(e.text));
        break;
      case 'quiet-done':
        finished(e);
        break;
      case 'run':
        if (S.last && e.runId === S.last.id && (e.state === 'merged' || e.state === 'discarded')) S.last.state = e.state;
        break;
    }
  }

  $('log').addEventListener('click', async ev => {
    const b = ev.target.closest('[data-act]');
    if (!b) return;
    const id = b.closest('[data-run]').dataset.run;
    const acts = b.parentElement;
    if (b.dataset.act === 'look') { Ocadox.showMain(); return; }
    try {
      if (b.dataset.act === 'merge') {
        const r = await Ocadox.call('merge', id);
        acts.outerHTML = r.ok ? '<div class="brain">Merged into your project.</div>' : `<div class="fail">${esc(r.message)}</div>`;
      } else {
        await Ocadox.call('discard', id);
        acts.outerHTML = '<div class="brain">Dropped.</div>';
      }
    } catch (e) {
      say('ocadox fail', esc(e.message));
    }
  });

  $('form').addEventListener('submit', ev => {
    ev.preventDefault();
    const t = $('text').value.trim();
    if (!t || S.busy) return;
    $('text').value = '';
    send(t);
  });
  $('text').addEventListener('keydown', ev => {
    if (ev.key === 'Enter' && !ev.shiftKey) { ev.preventDefault(); $('form').requestSubmit(); }
  });
  for (const r of document.querySelectorAll('input[name="mode"]')) {
    r.addEventListener('change', () => {
      $('text').placeholder = mode() === 'ask' ? 'Ask about this project' : (followable() ? 'Keep going on the last job' : 'What should Ocadox do? (@ada for a worker)');
    });
  }
  document.addEventListener('keydown', ev => { if (ev.key === 'Escape' && S.open) setOpen(false); });
  // Drag the bubble anywhere: a press that moves a few pixels drags it (Ocadox
  // remembers where); a press that doesn't opens the chat.
  const D = { x: 0, y: 0, down: false, at: 0 };
  $('bubble').addEventListener('pointerdown', ev => {
    if (ev.button !== 0) return;
    Object.assign(D, { x: ev.screenX, y: ev.screenY, down: true });
  });
  $('bubble').addEventListener('pointermove', ev => {
    if (!D.down || Math.hypot(ev.screenX - D.x, ev.screenY - D.y) < 4) return;
    D.down = false; D.at = Date.now();
    if (Ocadox.isDesktop) Ocadox.miniDrag().catch(() => {});
  });
  window.addEventListener('pointerup', () => { D.down = false; });
  $('bubble').addEventListener('click', ev => {
    // The system takes over the mouse while dragging, so a click that ends a
    // drag (where one arrives at all) comes right after it starts.
    if (Date.now() - D.at < 300) { ev.preventDefault(); return; }
    setOpen(true);
  });
  if (Ocadox.isDesktop && Ocadox.onMiniShrink) Ocadox.onMiniShrink(() => { S.open = false; $('bubble').hidden = false; $('panel').hidden = true; });
  $('close').addEventListener('click', () => setOpen(false));
  $('openMain').addEventListener('click', () => Ocadox.showMain());

  say('empty', 'Ask about this project, or switch to Do and tell Ocadox what to change. It runs on your own models.');
  Ocadox.on(onEvent);
  Ocadox.connect(() => {});
  Ocadox.call('state').then(st => {
    const ws = String(st.workspace || '').split(/[\\/]/).filter(Boolean).pop();
    if (ws) $('where').textContent = ws;
  }).catch(() => {});
})();
