// Ocadox on a phone: one chat at a time with your own models, in Ocadox's own
// look. Ask talks it through, Do changes the project in its own copy (you
// merge), Plan shows the steps first. The strip at the top is the brain:
// one segment per model, lit while that model works.
(function () {
  'use strict';
  const $ = id => document.getElementById(id);
  const S = {
    thread: '',        // the open chat ('' = a new one)
    turns: [],         // its turns, from the engine
    mode: 'ask',
    images: [],        // [{name, data}] waiting to be sent
    commands: [],
    models: [],        // from state(): id, loaded, availability, vram
    working: {},       // model id -> runId while it streams/works
    live: {},          // runId -> {text, model, reason, steps, approvals}
    busy: false,
    slashPick: 0,
  };

  // ---------- helpers ----------
  const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  function toast(msg, ms = 3200) {
    const t = $('toast');
    t.textContent = msg; t.hidden = false;
    clearTimeout(toast.t); toast.t = setTimeout(() => { t.hidden = true; }, ms);
  }
  async function api(m, ...a) {
    try { return await Ocadox.call(m, ...a); } catch (e) { toast(e.message || String(e), 5000); throw e; }
  }
  function ago(secs) {
    const d = Math.max(0, Date.now() / 1000 - secs);
    if (d < 60) return 'just now';
    if (d < 3600) return `${Math.floor(d / 60)} min ago`;
    if (d < 86400) return `${Math.floor(d / 3600)} h ago`;
    return new Date(secs * 1000).toLocaleDateString();
  }

  // A small, safe markdown: code blocks, inline code, bold, italics,
  // headings, lists and links. Everything is escaped first.
  function md(src) {
    const parts = String(src || '').split(/```/);
    let out = '';
    parts.forEach((p, i) => {
      if (i % 2) {
        const nl = p.indexOf('\n');
        const code = nl >= 0 ? p.slice(nl + 1) : p;
        out += `<pre><code>${esc(code.replace(/\n$/, ''))}</code></pre>`;
        return;
      }
      const lines = p.split('\n');
      let list = null, para = [];
      const flushPara = () => { if (para.length) { out += `<p>${inline(para.join('\n')).replace(/\n/g, '<br>')}</p>`; para = []; } };
      const flushList = () => { if (list) { out += `<${list.tag}>${list.items.map(x => `<li>${inline(x)}</li>`).join('')}</${list.tag}>`; list = null; } };
      for (const l of lines) {
        const h = l.match(/^#{1,4}\s+(.*)/);
        const ul = l.match(/^\s*[-*•]\s+(.*)/);
        const ol = l.match(/^\s*\d+[.)]\s+(.*)/);
        if (h) { flushPara(); flushList(); out += `<h3>${inline(h[1])}</h3>`; }
        else if (ul || ol) {
          flushPara();
          const tag = ul ? 'ul' : 'ol';
          if (list && list.tag !== tag) flushList();
          list = list || { tag, items: [] };
          list.items.push((ul || ol)[1]);
        } else if (!l.trim()) { flushPara(); flushList(); }
        else { flushList(); para.push(l); }
      }
      flushPara(); flushList();
    });
    return out;
  }
  function inline(s) {
    return esc(s)
      .replace(/`([^`]+)`/g, '<code>$1</code>')
      .replace(/\*\*([^*]+)\*\*/g, '<b>$1</b>')
      .replace(/(^|[\s(])\*([^*\n]+)\*/g, '$1<i>$2</i>')
      .replace(/\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g, '<a href="$2" target="_blank" rel="noopener">$1</a>');
  }

  // ---------- the brain strip ----------
  function lobeState(m) {
    if (S.working[m.id]) return 'working';
    if (m.state === 'loading') return 'loading';
    if (m.loaded || m.state === 'resident') return 'resident';
    return 'idle';
  }
  function drawStrip() {
    const ms = S.models.filter(m => m.enabled !== false);
    $('lobes').innerHTML = ms.map(m => {
      const gb = (m.vram && m.vram.total) || 4;
      return `<span class="lobe" style="--w:${Math.max(1, Math.round(gb))}" data-state="${lobeState(m)}" title="${esc(m.id)}"></span>`;
    }).join('') || '<span class="lobe"></span>';
    const busy = ms.filter(m => S.working[m.id]).map(m => m.id);
    $('stripNote').innerHTML = busy.length ? `<b>${esc(busy[0])}</b>${busy.length > 1 ? ` +${busy.length - 1}` : ''}` : `${ms.filter(m => lobeState(m) === 'resident').length} of ${ms.length} awake`;
  }
  async function loadState() {
    try {
      const st = await Ocadox.call('state');
      S.models = st.models || [];
      $('project').textContent = st.demo ? 'demo' : (st.workspace || '').split(/[\\/]/).filter(Boolean).pop() || '';
      for (const p of st.pending || []) addApproval(p);
      drawStrip();
    } catch (e) { $('stripNote').textContent = 'not connected'; }
  }
  async function showBrain() {
    let st;
    try { st = await api('state'); } catch (_) { return; }
    S.models = st.models || [];
    drawStrip();
    const picks = {};
    for (const m of S.models) {
      for (const [skill, sc] of Object.entries(m.scores || {})) {
        const v = typeof sc === 'number' ? sc : (sc && sc.score);
        if (v == null || m.enabled === false) continue;
        if (!picks[skill] || v > picks[skill].v) picks[skill] = { v, id: m.id };
      }
    }
    const used = st.vram ? `${st.vram.used} of ${st.vram.budget} GB in use` : '';
    let machines = [];
    try { machines = (await Ocadox.call('machines')).filter(m => m.id !== 'local'); } catch (_) {}
    const mline = m => {
      if (m.online !== true) return `<p class="gpu"><b>${esc(m.name || m.id)}</b>: ${m.online === false ? 'offline' : 'connecting…'}</p>`;
      if (m.gpu_error) return `<p class="gpu"><b>${esc(m.name || m.id)}</b>: the GPU stopped answering, so it gets no work. Restart it.</p>`;
      const g = m.gpu || {}, hw = m.hw || {};
      const bits = [g.util_pct != null ? `GPU ${Math.round(g.util_pct)}%${g.temp_c != null ? ` at ${Math.round(g.temp_c)}°C` : ''}` : 'no GPU found',
        g.vram_total_gb ? `${(+g.vram_used_gb).toFixed(1)} of ${(+g.vram_total_gb).toFixed(1)} GB` : '',
        hw.cpu_load != null ? `CPU load ${(+hw.cpu_load).toFixed(1)} / ${hw.cpu_count}` : '', hw.ram_total_gb ? `RAM ${hw.ram_used_gb} of ${hw.ram_total_gb} GB` : ''].filter(Boolean);
      return `<p class="gpu"><b>${esc(m.name || m.id)}</b>: ${esc(bits.join(' · '))}</p>`;
    };
    const hw = st.hw && st.hw.gpu ? ` · ${esc(st.hw.gpu.name || '')}` : '';
    sheet('The brain', `
      ${used ? `<p class="gpu">${machines.length ? '<b>This computer</b>: ' : ''}${esc(used)}${hw}</p>` : ''}
      ${machines.map(mline).join('')}
      ${Object.keys(picks).length ? `<dl class="picks">${Object.entries(picks).map(([k, p]) => `<dt>${esc(k)}</dt><dd><b>${esc(p.id)}</b></dd>`).join('')}</dl>` : ''}
      <ul class="lobe-list">${S.models.map(m => {
        const s = lobeState(m);
        const word = { working: 'working', loading: 'waking up', resident: 'awake', idle: m.enabled === false ? 'off' : 'asleep' }[s];
        return `<li data-state="${s}"><span class="sw"></span><span>${esc(m.id)}</span><span class="st">${word}</span></li>`;
      }).join('')}</ul>`);
  }

  // ---------- the drawer ----------
  async function loadThreads() {
    let list = [];
    try { list = await Ocadox.call('threads'); } catch (_) { return; }
    $('threads').innerHTML = list.map(t => `
      <li><button type="button" data-id="${esc(t.id)}" ${t.id === S.thread ? 'aria-current="true"' : ''}>
        <b>${t.working ? '<i class="on" aria-label="working"></i>' : ''}${esc(t.title || 'Chat')}</b>
        <span>${esc(ago(t.updated))}${t.last ? ' · ' + esc(String(t.last).slice(0, 60)) : ''}</span>
      </button></li>`).join('') || '<li><span class="sub" style="padding:8px 10px;display:block">No chats yet.</span></li>';
  }
  function openDrawer(open) {
    $('drawer').hidden = !open;
    $('menuBtn').setAttribute('aria-expanded', String(open));
    if (open) loadThreads();
  }

  // ---------- a chat ----------
  async function openThread(id) {
    S.thread = id || '';
    S.turns = [];
    if (id) {
      try {
        const t = await api('thread', id);
        S.turns = t.turns || [];
        $('chatTitle').textContent = t.title || 'Chat';
      } catch (_) { S.thread = ''; }
    }
    if (!S.thread) $('chatTitle').textContent = 'New chat';
    try { history.replaceState(null, '', S.thread ? `#${S.thread}` : location.pathname); } catch (_) {}
    render();
    scrollDown(true);
    openDrawer(false);
  }
  async function refresh() {
    if (!S.thread) return;
    try {
      const t = await Ocadox.call('thread', S.thread);
      S.turns = t.turns || [];
      $('chatTitle').textContent = t.title || 'Chat';
      render();
    } catch (_) {}
  }

  function active(turn) { return ['planning', 'running', 'queued', 'waiting', 'checking', 'merging', 'plan'].includes(turn.state) || (!turn.answer && !['done', 'review', 'failed', 'stopped', 'merged', 'discarded'].includes(turn.state)); }

  function render() {
    $('empty').hidden = S.turns.length > 0;
    $('turns').innerHTML = S.turns.map(turnHtml).join('');
    S.turns.forEach(t => { for (const p of t.media || []) loadMedia(t.run_id, p); });
    S.busy = S.turns.some(active);
    syncSend();
  }

  function turnHtml(t) {
    const L = S.live[t.run_id] || {};
    const on = active(t);
    const kind = { do: 'Do', plan: 'Plan' }[t.mode];
    let h = `<li class="you">${kind ? `<span class="kind">${kind}</span>` : ''}${esc(t.text)}${t.images ? `<span class="kind">+ ${t.images} picture${t.images > 1 ? 's' : ''}</span>` : ''}</li>`;
    const bad = ['failed', 'stopped'].includes(t.state);
    h += `<li class="lobe-says${on ? ' live' : ''}${bad ? ' bad' : ''}" data-run="${esc(t.run_id)}">`;

    if (t.mode === 'ask') {
      const text = t.answer || L.text || '';
      if (!text && on) h += `<div class="doing">${L.model ? `<b>${esc(L.model)}</b> is thinking` : 'Waking the brain'}…</div>`;
      h += `<div class="text">${md(text)}${on && text ? '<span class="cursor"></span>' : ''}</div>`;
    } else {
      h += workHtml(t, L, on);
    }
    for (const a of Object.values(L.approvals || {})) h += approvalHtml(a);
    if (L.plan && t.state === 'plan') h += planHtml(t, L.plan);
    h += `<div class="media" data-media="${esc(t.run_id)}"></div>`;
    const who = credit(t, L);
    if (!on) h += `<div class="credit">${who}${t.mode === 'ask' && t.answer ? `<button type="button" data-copy="${esc(t.run_id)}">Copy</button>` : ''}</div>`;
    else if (who) h += `<div class="credit">${who}</div>`;
    return h + '</li>';
  }

  function credit(t, L) {
    const ms = new Set();
    for (const s of t.steps || L.steps || []) if (s.model) ms.add(s.model);
    if (L.model) ms.add(L.model);
    if (!ms.size) return '';
    return `via ${[...ms].slice(0, 3).map(m => `<b>${esc(m)}</b>`).join(', ')}${L.reason ? ` · ${esc(L.reason)}` : ''}`;
  }

  function workHtml(t, L, on) {
    const steps = (L.steps && L.steps.length ? L.steps : t.steps) || [];
    let h = '';
    if (t.answer && !on) h += `<div class="text">${md(t.answer)}</div>`;
    else if (on && !steps.length) h += `<div class="doing">${L.model ? `<b>${esc(L.model)}</b> is planning` : 'Making a plan'}…</div>`;
    if (!steps.length && on) return h;
    h += '<div class="readout">';
    if (steps.length) {
      h += `<ol class="steps">${steps.map(s => `<li data-s="${esc(s.status)}"><span class="dot"></span><span><span class="goal">${esc(s.goal)}</span>${s.model ? ` <span class="who">${esc(s.model)}</span>` : ''}</span></li>`).join('')}</ol>`;
    }
    if (!on && t.files) h += `<div class="changes">${t.files} file${t.files > 1 ? 's' : ''} changed <span class="add">+${t.added}</span> <span class="del">−${t.removed}</span></div>`;
    if (!on && t.files && ['done', 'review', 'failed', 'stopped'].includes(t.state)) {
      const ok = ['done', 'review'].includes(t.state);
      h += `<div class="acts">
        ${ok ? `<button class="btn hot" type="button" data-act="merge" data-run="${esc(t.run_id)}">Merge</button>` : ''}
        <button class="btn" type="button" data-act="diff" data-run="${esc(t.run_id)}">See changes</button>
        <button class="btn quiet" type="button" data-act="discard" data-run="${esc(t.run_id)}">Drop</button>
      </div>`;
    } else if (t.state === 'merged') h += '<div class="changes">Merged into the project.</div>';
    else if (t.state === 'discarded') h += '<div class="changes">Dropped.</div>';
    return h + '</div>';
  }

  function approvalHtml(a) {
    return `<div class="ask-card"><span>Ocadox wants to run this. Allow it?</span><code>${esc(a.command)}</code>
      <div class="acts"><button class="btn hot" type="button" data-allow="${esc(a.id)}">Allow</button>
      <button class="btn" type="button" data-deny="${esc(a.id)}">Deny</button></div></div>`;
  }
  function planHtml(t, steps) {
    return `<div class="ask-card"><span>Here's the plan. Start it?</span>
      <div class="acts"><button class="btn hot" type="button" data-act="approvePlan" data-run="${esc(t.run_id)}">Start</button>
      <button class="btn" type="button" data-act="stop" data-run="${esc(t.run_id)}">Cancel</button></div></div>`;
  }

  const mediaCache = {};
  async function loadMedia(runId, path) {
    const key = runId + '|' + path;
    const box = document.querySelector(`[data-media="${CSS.escape(runId)}"]`);
    if (!box || box.querySelector(`[data-key="${CSS.escape(key)}"]`)) return;
    let f = mediaCache[key];
    if (!f) {
      try { f = mediaCache[key] = await Ocadox.call('runFile', runId, path); } catch (e) { return; }
    }
    const src = `data:${f.mime};base64,${f.data}`;
    const el = f.mime.startsWith('image/') ? `<img alt="${esc(f.name)}" src="${src}">`
      : f.mime.startsWith('audio/') ? `<audio controls src="${src}"></audio>`
      : `<video controls playsinline src="${src}"></video>`;
    const live = document.querySelector(`[data-media="${CSS.escape(runId)}"]`);
    if (live) live.insertAdjacentHTML('beforeend', `<div data-key="${esc(key)}">${el}</div>`);
  }

  function scrollDown(force) {
    const c = $('chat');
    const near = c.scrollHeight - c.scrollTop - c.clientHeight < 140;
    if (force || near) requestAnimationFrame(() => { c.scrollTop = c.scrollHeight; });
  }

  // Redraw one turn in place (cheap enough for token streams).
  let drawPending = new Set();
  function redrawRun(runId) {
    drawPending.add(runId);
    if (redrawRun.f) return;
    redrawRun.f = requestAnimationFrame(() => {
      redrawRun.f = 0;
      for (const id of drawPending) {
        const t = S.turns.find(x => x.run_id === id);
        const li = document.querySelector(`.lobe-says[data-run="${CSS.escape(id)}"]`);
        if (!t || !li) continue;
        const tmp = document.createElement('ol');
        tmp.innerHTML = turnHtml(t);
        const media = li.querySelector('.media');
        const fresh = tmp.querySelector('.lobe-says');
        const newMedia = fresh.querySelector('.media');
        if (media && newMedia) newMedia.replaceWith(media);
        li.replaceWith(fresh);
      }
      drawPending.clear();
      scrollDown(false);
    });
  }

  function addApproval(p) {
    const L = S.live[p.runId] = S.live[p.runId] || {};
    L.approvals = L.approvals || {};
    L.approvals[p.id] = p;
    redrawRun(p.runId);
    if (document.hidden) Ocadox.notify('Ocadox needs a yes', p.command);
  }

  // ---------- events ----------
  function onEvent(e) {
    const id = e.runId;
    const L = id ? (S.live[id] = S.live[id] || {}) : null;
    const mine = id && S.turns.some(t => t.run_id === id);
    switch (e.type) {
      case 'model': {
        const m = S.models.find(x => x.id === e.id);
        if (m) { m.state = e.state; m.loaded = e.state === 'resident' || e.state === 'adapter'; drawStrip(); }
        break;
      }
      case 'route':
        if (L) { L.model = e.model; L.reason = e.reason; }
        for (const k of Object.keys(S.working)) if (S.working[k] === id) delete S.working[k];
        if (e.model) S.working[e.model] = id;
        drawStrip();
        if (mine) redrawRun(id);
        break;
      case 'token':
        if (!L) break;
        if (e.model && S.working[e.model] !== id) { S.working[e.model] = id; drawStrip(); }
        // Ask answers stream; work streams are code, shown as steps instead.
        if (mine && S.turns.find(t => t.run_id === id).mode === 'ask') {
          if (L.stepId && L.stepId !== e.stepId) L.text = '';
          L.stepId = e.stepId;
          L.text = (L.text || '') + e.text;
          L.model = e.model || L.model;
          redrawRun(id);
        }
        break;
      case 'plan':
        if (L) { L.steps = e.steps; L.plan = e.steps; if (mine) redrawRun(id); }
        break;
      case 'step':
        if (L && e.step) {
          L.steps = L.steps || [];
          const i = L.steps.findIndex(s => s.id === e.step.id);
          if (i >= 0) L.steps[i] = e.step; else L.steps.push(e.step);
          if (mine) redrawRun(id);
        }
        break;
      case 'answer':
        if (L && mine) { L.text = e.text; L.model = e.model || L.model; redrawRun(id); }
        break;
      case 'approval':
        addApproval(e);
        break;
      case 'approval-done':
        for (const l of Object.values(S.live)) if (l.approvals) delete l.approvals[e.id];
        if (id) redrawRun(id); else render();
        break;
      case 'media':
        if (e.state === 'made' && mine) loadMedia(id, e.path);
        break;
      case 'run':
        if (['done', 'review', 'failed', 'stopped', 'merged', 'discarded'].includes(e.state)) {
          for (const k of Object.keys(S.working)) if (S.working[k] === id) delete S.working[k];
          drawStrip();
        }
        if (mine) {
          const t = S.turns.find(x => x.run_id === id);
          if (t && e.state) { t.state = e.state; redrawRun(id); }
          if (['merged', 'discarded'].includes(e.state)) refresh();
        }
        break;
      case 'thread':
        if (e.id === S.thread) {
          if (e.done) {
            refresh().then(() => {
              const t = S.turns.find(x => x.run_id === id);
              if (t && document.hidden) Ocadox.notify('Ocadox', (t.answer || 'Done').slice(0, 140));
            });
          } else if (!mine) refresh();
        } else if (e.done && document.hidden) {
          Ocadox.notify('Ocadox finished', 'A chat has an answer.');
        }
        if (!$('drawer').hidden) loadThreads();
        break;
    }
  }

  // ---------- sending ----------
  function syncSend() {
    const empty = !$('msg').value.trim();
    $('send').disabled = empty || S.busy;
    $('send').hidden = S.busy;
    $('stop').hidden = !S.busy;
    $('msg').placeholder = { ask: 'Ask Ocadox', do: 'Tell Ocadox what to change', plan: 'What should Ocadox plan?' }[S.mode];
  }
  function grow() {
    const m = $('msg');
    m.style.height = 'auto';
    m.style.height = Math.min(m.scrollHeight, window.innerHeight * 0.4) + 'px';
  }
  async function send() {
    const text = $('msg').value.trim();
    if (!text || S.busy) return;
    hideSlash();
    const extra = S.images.length ? { images: S.images } : {};
    S.busy = true; syncSend();
    let r;
    try {
      r = await api('threadSend', S.thread, text, S.mode, extra);
    } catch (_) { S.busy = false; syncSend(); return; }
    $('msg').value = ''; grow();
    S.images = []; drawAttached();
    if (!S.thread) {
      S.thread = r.thread;
      try { history.replaceState(null, '', `#${S.thread}`); } catch (_) {}
    }
    await refresh();
    scrollDown(true);
  }
  async function stop() {
    const t = [...S.turns].reverse().find(active);
    if (t) await api('stopRun', t.run_id).catch(() => {});
  }

  // ---------- pictures ----------
  function drawAttached() {
    const box = $('attached');
    box.hidden = !S.images.length;
    box.innerHTML = S.images.map((im, i) => `<figure><img alt="${esc(im.name)}" src="${im.data}"><button type="button" data-unattach="${i}" aria-label="Remove ${esc(im.name)}">×</button></figure>`).join('');
  }
  function shrink(file) {
    // Phone photos are huge: send them at most 1600 px wide.
    return new Promise((ok, no) => {
      const img = new Image();
      img.onload = () => {
        const k = Math.min(1, 1600 / Math.max(img.width, img.height));
        const c = document.createElement('canvas');
        c.width = Math.round(img.width * k); c.height = Math.round(img.height * k);
        c.getContext('2d').drawImage(img, 0, 0, c.width, c.height);
        URL.revokeObjectURL(img.src);
        ok({ name: file.name || 'photo.jpg', data: c.toDataURL('image/jpeg', 0.88) });
      };
      img.onerror = no;
      img.src = URL.createObjectURL(file);
    });
  }

  // ---------- slash commands ----------
  function hideSlash() { $('slash').hidden = true; }
  function showSlash() {
    const v = $('msg').value;
    const m = v.match(/^\/(\S*)$/);
    if (!m || !S.commands.length) return hideSlash();
    const hits = S.commands.filter(c => c.name.startsWith(m[1])).slice(0, 8);
    if (!hits.length) return hideSlash();
    S.slashPick = Math.min(S.slashPick, hits.length - 1);
    $('slash').innerHTML = hits.map((c, i) => `<li role="option" data-cmd="${esc(c.name)}" aria-selected="${i === S.slashPick}"><b>/${esc(c.name)}</b>${c.summary ? `<span>${esc(c.summary.replace(/:?\s*\$ARGUMENTS/g, '').trim())}</span>` : ''}</li>`).join('');
    $('slash').hidden = false;
  }
  function pickSlash(name) {
    $('msg').value = `/${name} `;
    hideSlash(); grow(); syncSend(); $('msg').focus();
  }

  // ---------- sheets ----------
  function sheet(title, html) {
    $('sheetTitle').textContent = title;
    $('sheetBody').innerHTML = html;
    const d = $('sheet');
    if (!d.open) d.showModal();
  }
  async function showDiff(runId) {
    let r;
    try { r = await api('diff', runId); } catch (_) { return; }
    const lines = String(r.diff || '').split('\n').map(l => {
      const c = l.startsWith('+') && !l.startsWith('+++') ? 'a' : l.startsWith('-') && !l.startsWith('---') ? 'd' : l.startsWith('@@') || l.startsWith('diff ') ? 'h' : '';
      return c ? `<span class="${c}">${esc(l)}</span>` : esc(l);
    }).join('\n');
    const doubts = Object.entries(r.doubts || {});
    sheet('Changes', `${doubts.length ? `<p class="gpu">Ocadox was unsure about ${doubts.reduce((n, [, v]) => n + v.length, 0)} line(s) in ${doubts.map(([p]) => esc(p)).join(', ')}. Look at those first.</p>` : ''}<pre class="diff">${lines || 'No changes.'}</pre>
      <div class="acts" style="margin-top:12px"><button class="btn hot" type="button" data-act="merge" data-run="${esc(runId)}">Merge</button><button class="btn quiet" type="button" data-act="discard" data-run="${esc(runId)}">Drop</button></div>`);
  }
  function chatOptions(id, title) {
    sheet('This chat', `<label class="field">Name<input id="renameIn" value="${esc(title)}" maxlength="80"></label>
      <div class="acts"><button class="btn hot" type="button" data-rename="${esc(id)}">Save</button>
      <button class="btn quiet" type="button" data-delete="${esc(id)}">Delete chat</button></div>`);
  }

  // ---------- wiring ----------
  async function act(what, runId) {
    if (what === 'diff') return showDiff(runId);
    if (what === 'merge') {
      const r = await api('merge', runId).catch(() => null);
      if (r) { toast('Merged into the project.'); $('sheet').close(); }
    } else if (what === 'discard') {
      await api('discard', runId).catch(() => {});
      $('sheet').close();
    } else if (what === 'approvePlan') {
      const L = S.live[runId] || {};
      await api('approvePlan', runId, L.plan || null).catch(() => {});
      L.plan = null;
    } else if (what === 'stop') {
      await api('stopRun', runId).catch(() => {});
    }
    refresh();
  }

  document.addEventListener('click', async e => {
    const b = e.target.closest('button, li[data-cmd]');
    if (!b) return;
    const d = b.dataset;
    if (d.id) return openThread(d.id);
    if (d.act) return act(d.act, d.run);
    if (d.allow || d.deny) {
      await api('approve', d.allow || d.deny, !!d.allow, false).catch(() => {});
      for (const l of Object.values(S.live)) if (l.approvals) delete l.approvals[d.allow || d.deny];
      return render();
    }
    if (d.copy) {
      const t = S.turns.find(x => x.run_id === d.copy);
      try { await navigator.clipboard.writeText(t.answer || ''); toast('Copied.'); } catch (_) { toast('Copying isn\'t allowed here.'); }
      return;
    }
    if (d.unattach) { S.images.splice(+d.unattach, 1); return drawAttached(); }
    if (d.cmd) return pickSlash(d.cmd);
    if (d.rename) {
      const name = $('renameIn').value.trim();
      if (name) await api('threadRename', d.rename, name).catch(() => {});
      $('sheet').close(); return refresh();
    }
    if (d.delete) {
      await api('threadDelete', d.delete).catch(() => {});
      $('sheet').close(); return openThread('');
    }
  });

  $('fullLink').onclick = () => { try { sessionStorage.setItem('ocadox-full', '1'); } catch (_) {} };
  $('menuBtn').onclick = () => openDrawer(true);
  $('scrim').onclick = () => openDrawer(false);
  $('newBtn').onclick = () => openThread('');
  $('drawerNew').onclick = () => openThread('');
  $('strip').onclick = showBrain;
  $('brainBtn').onclick = () => { openDrawer(false); showBrain(); };
  $('sheetClose').onclick = () => $('sheet').close();
  $('sheet').addEventListener('click', e => { if (e.target === $('sheet')) $('sheet').close(); });
  $('chatTitle').parentElement.onclick = () => { if (S.thread) chatOptions(S.thread, $('chatTitle').textContent); };
  document.addEventListener('keydown', e => { if (e.key === 'Escape' && !$('drawer').hidden) openDrawer(false); });

  document.querySelectorAll('.modes button').forEach(b => b.onclick = () => {
    S.mode = b.dataset.mode;
    document.querySelectorAll('.modes button').forEach(x => x.setAttribute('aria-checked', String(x === b)));
    try { localStorage.setItem('ocadox-m-mode', S.mode); } catch (_) {}
    syncSend(); $('msg').focus();
  });

  $('form').onsubmit = e => { e.preventDefault(); send(); };
  $('stop').onclick = stop;
  $('msg').addEventListener('input', () => { grow(); syncSend(); S.slashPick = 0; showSlash(); });
  $('msg').addEventListener('keydown', e => {
    if (!$('slash').hidden) {
      const n = $('slash').children.length;
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); S.slashPick = (S.slashPick + (e.key === 'ArrowDown' ? 1 : n - 1)) % n; return showSlash(); }
      if (e.key === 'Tab' || (e.key === 'Enter' && !e.shiftKey)) { e.preventDefault(); return pickSlash($('slash').children[S.slashPick].dataset.cmd); }
      if (e.key === 'Escape') return hideSlash();
    }
    // Enter sends on a keyboard; phones use the send button (Enter is a new line there).
    if (e.key === 'Enter' && !e.shiftKey && !matchMedia('(pointer: coarse)').matches) { e.preventDefault(); send(); }
  });
  $('file').onchange = async e => {
    for (const f of [...e.target.files].slice(0, 4)) {
      try { S.images.push(await shrink(f)); } catch (_) { toast(`Couldn't read ${f.name}.`); }
    }
    e.target.value = '';
    drawAttached();
  };
  document.addEventListener('visibilitychange', () => { if (!document.hidden) { refresh(); loadState(); } });

  // ---------- start ----------
  try {
    const m = localStorage.getItem('ocadox-m-mode');
    if (m) document.querySelector(`.modes [data-mode="${m}"]`)?.click();
  } catch (_) {}
  if (!Ocadox.hasToken()) {
    $('empty').innerHTML = '<p class="hello">Not paired yet</p><p class="hint">On the computer running Ocadox, run <b>ocadox pair</b> and scan the code, or open the link it shows.</p>';
  }
  Ocadox.on(onEvent);
  Ocadox.connect(ok => {
    $('conn').textContent = ok ? 'Connected' : 'Reconnecting…';
    if (ok) { loadState(); refresh(); }
  });
  Ocadox.call('commands').then(c => { S.commands = c || []; }).catch(() => {});
  openThread(location.hash.slice(1));
})();
