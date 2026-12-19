(function () {
  'use strict';

  // A phone browser gets the chat (/m), unless you chose the full Ocadox there.
  try {
    if (!Ocadox.isDesktop && location.protocol.startsWith('http') && matchMedia('(max-width: 640px) and (pointer: coarse)').matches && sessionStorage.getItem('ocadox-full') !== '1') {
      location.replace('/m');
      return;
    }
  } catch (_) { /* stay on the full Ocadox */ }

  const $ = id => document.getElementById(id);
  const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
  const SKILLS = ['plan', 'code', 'reason', 'write', 'vision', 'fast'];
  const SKILL_NAMES = { plan: 'Plan', code: 'Code', reason: 'Reason', write: 'Write', vision: 'Vision', fast: 'Fast' };
  const STATE_TEXT = { working: 'Working', loading: 'Loading into VRAM', resident: 'In VRAM, idle', unloaded: 'Not loaded' };
  const AVAIL_TEXT = { missing: 'Not downloaded', offline: 'Backend offline', disabled: 'Turned off', no_tools: "Can't use tools", 'gpu-down': 'GPU stopped', 'no backend': 'No backend' };
  const usable = m => m.enabled && (m.availability === 'ready' || m.availability === 'unknown');
  const RUN_TEXT = {
    planning: 'The brain is planning…', running: 'Lobes are working…', checking: 'Running your checks…',
    review: 'Waiting for you.', queued: 'Waiting for the run ahead of it.',
    done: 'Finished.', failed: 'Stopped with an error.', stopped: 'Stopped.', merged: 'Merged into your project.', discarded: 'Discarded.',
  };
  const ROUTING_HELP = {
    rules: 'Each kind of step goes to the model named in your config rules.',
    scores: 'Each step goes to the model with the best skill score that fits, preferring ones already loaded.',
    learned: 'Like scores, but adjusted by how often each model’s work passed your checks.',
  };
  const ACTIVE = ['planning', 'running', 'checking', 'review', 'queued'];

  const S = {
    state: null,
    modelState: {},
    runId: null,
    run: null,
    steps: new Map(),
    routes: {},
    looks: {},
    tourneys: {},
    replays: new Set(),
    planner: null,
    streamStep: null,
    pendingApproval: null,
    pmode: 'build',
    commands: [],
    schedules: [],
  };

  // ---------------------------------------------------------------------------
  // Toasts that come from Ocadox rather than from something you just clicked:
  // held back while a quiet task runs.
  function notice(msg) {
    if (S.quietRuns && S.quietRuns.size) return;
    toast(msg);
  }

  function toast(msg) {
    const t = $('toast');
    t.textContent = msg; t.hidden = false;
    clearTimeout(toast.timer);
    toast.timer = setTimeout(() => { t.hidden = true; }, 6000);
  }

  async function api(method, ...args) {
    try { return await Ocadox.call(method, ...args); }
    catch (e) { toast(e.message); throw e; }
  }

  // Like api(), but returns null after showing the error instead of throwing.
  async function tryApi(method, ...args) {
    try { return await api(method, ...args); } catch { return null; }
  }

  let refreshTimer = 0;
  function refreshSoon() { clearTimeout(refreshTimer); refreshTimer = setTimeout(refresh, 150); }

  async function refresh() {
    let st;
    try { st = await Ocadox.call('state'); } catch (e) { toast(e.message); return; }
    S.state = st;
    if (typeof renderAde === 'function') renderAde();
    renderRunTabs();
    $('offlineBadge').hidden = !st.offline;
    if (st.setup_needed && !S.setupShown) { S.setupShown = true; openSetup(); }
    const segs = st.workspace.split('/').filter(Boolean);
    $('workspace').textContent = segs.length > 2 ? '…/' + segs.slice(-2).join('/') : st.workspace;
    $('workspace').title = st.workspace;
    $('demoTag').hidden = !st.demo;
    for (const m of st.models) {
      const cur = S.modelState[m.id];
      if (cur !== 'working' && cur !== 'loading') S.modelState[m.id] = m.loaded ? 'resident' : 'unloaded';
    }
    Scan.setModels(st.models.filter(m => usable(m) || m.loaded));
    for (const m of st.models) Scan.setState(m.id, S.modelState[m.id]);
    renderVitals(st.hw, st.vram);
    renderLobes();
    renderPins();
    renderRouting();
    renderGovernor(st.governor);
    if (!S.runId && st.runs.length) adoptRun(st.runs[st.runs.length - 1]);
    if (st.pending.length && !S.pendingApproval) showApproval(st.pending[0]);
  }

  function adoptRun(run) {
    S.runId = run.id; S.run = run;
    S.steps = new Map(run.steps.map(s => [s.id, s]));
    renderRun();
  }

  // ---- vitals -----------------------------------------------------------------
  function renderVitals(hw, vr) {
    hw = hw || {};
    const g = hw.gpu;
    const parts = S.state ? S.state.models.filter(m => m.loaded).map(m => ({ id: m.id, gb: m.vram.total })) : [];
    const used = vr ? vr.used : 0, budget = vr ? vr.budget : 1;
    $('vVram').textContent = `${used.toFixed(1)} of ${budget} GB`;
    $('vVramFill').style.width = '0';
    $('vVramModels').innerHTML = parts.map(p => {
      const st = S.modelState[p.id];
      const color = st === 'working' ? 'var(--hot-1)' : st === 'loading' ? 'var(--hot-2)' : 'var(--cold)';
      return `<i title="${esc(p.id)} ${p.gb.toFixed(1)} GB" style="width:${(p.gb / budget) * 100}%;background:${color}"></i>`;
    }).join('');
    Scan.setVram(used, budget, parts);
    $('vGpu').textContent = g ? `${Math.round(g.util_pct)}%${g.temp_c != null ? ` at ${Math.round(g.temp_c)}°C` : ' busy'}` : 'No GPU found';
    $('vPower').textContent = g && g.power_w != null ? `${Math.round(g.power_w)}${g.power_limit_w ? ` of ${Math.round(g.power_limit_w)}` : ''} W` : (g && g.unified ? 'Shared memory' : '–');
    $('vCpu').textContent = hw.cpu_load != null ? `load ${hw.cpu_load.toFixed(1)} / ${hw.cpu_count} cores` : '–';
    $('vRam').textContent = hw.ram_total_gb ? `${hw.ram_used_gb} of ${hw.ram_total_gb} GB` : '–';
  }

  // Your other machines (a VPS, a rented GPU, a box at home), each on its own
  // line under this computer's, as their node reports every few seconds.
  function renderRemote(rows) {
    S.remote = rows || [];
    const box = $('vitals');
    box.querySelectorAll('.rv').forEach(n => n.remove());
    const multi = S.remote.length > 0;
    box.classList.toggle('multi', multi);
    $('vWhoLocal').hidden = !multi;
    const gb = x => (+x || 0).toFixed(1);
    for (const m of S.remote) {
      const g = m.gpu || {}, hw = m.hw || {};
      S.gpuDown = S.gpuDown || {};
      if (m.online === true && m.gpu_error) {
        if (!S.gpuDown[m.id]) toast(`The GPU on ${m.name || m.id} stopped answering. Its models get no work until you restart it.`);
        S.gpuDown[m.id] = true;
        box.insertAdjacentHTML('beforeend', `<span class="rv vital-who"><i class="dot off"></i>${esc(m.name || m.id)}</span><span class="rv vital-value rv-off rv-bad" title="${esc(m.gpu_error)}">GPU stopped answering: restart ${esc(m.name || m.id)}</span>`);
        continue;
      }
      if (S.gpuDown[m.id]) { delete S.gpuDown[m.id]; toast(`The GPU on ${m.name || m.id} is back.`); }
      const who = `<span class="rv vital-who" title="${esc(g.name || m.id)}"><i class="dot ${m.online === false ? 'off' : m.online ? 'on' : ''}"></i>${esc(m.name || m.id)}</span>`;
      if (m.online !== true) {
        const why = m.online === false ? `Offline: ${m.error || 'not answering'}` : 'Connecting…';
        box.insertAdjacentHTML('beforeend', who + `<span class="rv vital-value rv-off" title="${esc(why)}">${esc(why.length > 90 ? why.slice(0, 88) + '…' : why)}</span>`);
        continue;
      }
      const vt = +g.vram_total_gb || +m.vram_gb || 0, vu = +g.vram_used_gb || 0;
      box.insertAdjacentHTML('beforeend', who +
        `<div class="rv vital vital-vram"><span class="vital-value">${gb(vu)} of ${gb(vt)} GB</span><span class="vram-bar" aria-hidden="true"><span class="rv-fill" style="width:${vt ? Math.min(100, vu / vt * 100).toFixed(0) : 0}%"></span></span></div>` +
        `<span class="rv vital-value">${g.util_pct != null ? `${Math.round(g.util_pct)}%${g.temp_c != null ? ` at ${Math.round(g.temp_c)}°C` : ''}` : 'No GPU found'}</span>` +
        `<span class="rv vital-value">${g.power_w != null ? `${Math.round(g.power_w)}${g.power_limit_w ? ` of ${Math.round(g.power_limit_w)}` : ''} W` : '–'}</span>` +
        `<span class="rv vital-value">${hw.cpu_load != null ? `load ${(+hw.cpu_load).toFixed(1)} / ${hw.cpu_count} cores` : '–'}</span>` +
        `<span class="rv vital-value">${hw.ram_total_gb ? `${hw.ram_used_gb} of ${hw.ram_total_gb} GB` : '–'}</span>`);
    }
  }

  // ---- lobes ------------------------------------------------------------------
  function lobeOrder(m) {
    if (m.loaded) return 0;
    if (usable(m)) return 1;
    return { missing: 2, offline: 3, disabled: 4 }[m.availability] ?? 5;
  }

  function renderLobes() {
    const st = S.state;
    if (!st.models.length) {
      $('lobes').innerHTML = '<li class="lobe"><p class="lobe-sub">No models yet. Add backends and models to ocadox.config.json, then restart.</p></li>';
      return;
    }
    const ready = st.models.filter(usable).length;
    $('lobesCount').textContent = `${ready} of ${st.models.length} available`;
    // Problems the config had that didn't stop it loading.
    const warn = (st.warnings || []).map(w => `<li class="lobe"><p class="lobe-sub warn">${esc(w)}</p></li>`).join('');
    const models = [...st.models].sort((a, b) => lobeOrder(a) - lobeOrder(b));
    $('lobes').innerHTML = warn + models.map(m => {
      const avail = !usable(m) && !m.loaded ? m.availability : null;
      const state = avail ? 'off' : (S.modelState[m.id] || 'unloaded');
      const label = avail ? AVAIL_TEXT[avail] : STATE_TEXT[state];
      const skills = SKILLS.filter(s => (m.skills[s] || 0) > 0);
      // The score routing uses: the estimate, corrected by real results once there are some.
      const sc = s => (m.scores && m.scores[s] ? m.scores[s].score : m.skills[s]) || 0;
      const measured = s => (m.scores && m.scores[s] ? m.scores[s].results : 0) || 0;
      const top = skills.reduce((a, s) => (sc(s) > sc(a) ? s : a), skills[0]);
      const anyMeasured = skills.some(s => measured(s) > 0);
      const hist = Object.entries(m.history || {}).map(([k, v]) => `${SKILL_NAMES[k] || k} ${v.pass}/${v.pass + v.fail}`).join(', ');
      const fix = avail === 'missing'
        ? (m.backend_kind === 'ollama' ? `Download it with <code>ollama pull ${esc(m.model)}</code> or <code>ocadox pull</code>.` : `Download ${esc(m.model)} in ${esc(m.backend)}.`)
        : avail === 'offline' ? `Start ${esc(m.backend)}, or turn this model off.`
        : avail === 'gpu-down' ? `The GPU on ${esc(m.machine || 'its machine')} stopped answering (it most likely dropped off from heat or power), so this model gets no work. Restart that machine; it comes back on by itself once the GPU answers.`
        : avail === 'no backend' ? `Its backend, ${esc(m.backend)}, isn't in the config's backends, so it gets no work. Add a backend with the id ${esc(m.backend)} in ocadox.config.json, or change this model's backend to one that's listed.`
        : avail === 'no_tools' ? 'Ocadox\'s agents work through tool calls, and this model can\'t make them, so it gets no work. If Ollama says it has no tool support, the model check can still test it with tools given as text: it comes back on if it passes.' : '';
      return `<li class="lobe" data-state="${state}">
        <div class="lobe-head"><span class="lobe-name">${esc(m.id)}</span><span class="lobe-state">${label}${m.adapter ? ' (' + esc(m.adapter) + ')' : ''}</span></div>
        <p class="lobe-sub">${esc(m.model)} on ${esc(m.backend)}. ${m.vram.total.toFixed(1)} GB at ${m.ctx.toLocaleString()} tokens${m.tok_s ? `, ${m.tok_s} tok/s` : ''}${m.resident_pref ? '. Always loaded' : ''}.</p>
        ${fix ? `<p class="lobe-sub warn">${fix}</p>` : ''}
        ${m.on_cpu ? `<p class="lobe-sub warn">${Math.round(m.on_cpu * 100)}% of it is running on the CPU because it didn't fit in the GPU, which makes it several times slower. Give it less context, or close other programs using the GPU.</p>` : ''}
        ${m.fits ? '' : `<p class="lobe-sub warn">Doesn't fit the VRAM budget. Longest context that fits: ${m.max_ctx ? m.max_ctx.toLocaleString() + ' tokens' : 'none'}.</p>`}
        ${avail === 'disabled' ? '' : `<div class="skills">${skills.map(s => { const n = measured(s); const tip = n ? `From ${n} checked result${n === 1 ? '' : 's'}, starting from an estimate of ${Math.round(m.skills[s])}` : 'An estimate. It changes as this model\'s work passes or fails checks.'; return `<span>${SKILL_NAMES[s]}</span><span class="bar ${s === top ? 'best' : ''}${n ? '' : ' est'}" title="${tip}"><i style="width:${Math.min(100, sc(s))}%"></i></span><span class="${n ? '' : 'est'}" title="${tip}">${Math.round(sc(s))}</span>`; }).join('')}</div>
        ${anyMeasured ? '' : '<p class="lobe-sub">Scores are estimates until this model\'s work is checked.</p>'}`}
        ${hist ? `<p class="lobe-sub">Passed checks: ${esc(hist)}</p>` : ''}
        ${doctorBadge(m.id)}
        ${m.adapters.length ? `<p class="lobe-sub">Adapters: ${m.adapters.map(esc).join(', ')}</p>` : ''}
        <div class="lobe-actions">
          ${m.loaded ? `<button class="btn" data-unload="${esc(m.id)}" ${m.resident_pref || state === 'working' ? 'disabled' : ''}>Unload</button>`
                     : `<button class="btn" data-load="${esc(m.id)}" ${m.fits && usable(m) ? '' : 'disabled'}>Load</button>`}
          <button class="btn btn-quiet" data-toggle="${esc(m.id)}" data-on="${m.enabled ? '0' : '1'}" ${state === 'working' ? 'disabled' : ''}>${m.enabled ? 'Turn off' : 'Turn on'}</button>
        </div>
      </li>`;
    }).join('');
  }

  function renderPins() {
    const st = S.state;
    $('pins').innerHTML = SKILLS.map(s => `<label for="pin-${s}">${SKILL_NAMES[s]}</label>
      <select id="pin-${s}" data-pin="${s}">
        <option value="">Automatic</option>
        ${st.models.filter(m => m.enabled).map(m => `<option value="${esc(m.id)}" ${st.pins[s] === m.id ? 'selected' : ''}>${esc(m.id)}</option>`).join('')}
      </select>`).join('');
  }

  function renderRouting() {
    const mode = S.state.routing;
    document.querySelectorAll('.routing button').forEach(b => b.setAttribute('aria-checked', String(b.dataset.mode === mode)));
    $('routingHelp').textContent = ROUTING_HELP[mode];
    const n = S.state.models.filter(usable).length;
    $('scanRouting').textContent = `Routing by ${mode}. ${n} of ${S.state.models.length} lobes available.`;
  }

  // ---- governor -----------------------------------------------------------------
  function renderGovernor(g) {
    const banner = $('pausedBanner');
    banner.hidden = !g.paused;
    banner.textContent = g.paused ? `Model work is paused: ${g.reasons.join(', ')}.` : '';
    $('pauseBtn').textContent = g.manual ? 'Resume models' : 'Pause models';
    if ($('limits').hidden) fillLimits(g.limits);
  }

  function fillLimits(l) {
    const f = $('limitsForm');
    f.vram_budget_gb.value = l.vram_budget_gb;
    f.gpu_power_limit_w.value = l.gpu_power_limit_w || 0;
    f.temp_limit_c.value = l.temp_limit_c || 95;
    f.cpu_quota_pct.value = l.cpu_quota_pct || 0;
    f.ram_max_gb.value = l.ram_max_gb || 0;
    f.max_concurrency.value = l.max_concurrency;
    f.pause_when_running.value = (l.pause_when_running || []).join(', ');
    updateOutputs();
  }

  function updateOutputs() {
    const f = $('limitsForm');
    $('oVram').textContent = `${f.vram_budget_gb.value} GB`;
    $('oPower').textContent = +f.gpu_power_limit_w.value ? `${f.gpu_power_limit_w.value} W` : 'No cap';
    $('oTemp').textContent = `${f.temp_limit_c.value}°C`;
    $('oCpu').textContent = +f.cpu_quota_pct.value ? `${f.cpu_quota_pct.value}%` : 'No cap';
    $('oRam').textContent = +f.ram_max_gb.value ? `${f.ram_max_gb.value} GB` : 'No cap';
    $('oConc').textContent = f.max_concurrency.value;
  }

  // The GPU power cap needs admin or root once; this shows whether Ocadox has it.
  async function powerCap() {
    const st = await api('powerCapStatus').catch(() => null);
    if (!st) return;
    $('capHow').textContent = st.supported && !st.ready && !st.mac ? 'Setting it needs an administrator (Windows) or root (Linux), once.' : st.how;
    $('capAllow').hidden = st.ready || !st.supported;
    $('setupPowerPart').hidden = st.ready || !st.supported || !!(S.setup && S.setup.demo);
    return st;
  }
  async function allowPowerCap(btn, note) {
    btn.disabled = true;
    const was = btn.textContent;
    btn.textContent = 'Waiting for permission…';
    try {
      const r = await api('allowPowerCap');
      (note ? (note.textContent = r.message) : toast(r.message));
    } catch (e) {
      (note ? (note.textContent = e.message || String(e)) : toast(e.message || String(e)));
    }
    btn.disabled = false; btn.textContent = was;
    powerCap();
  }
  function openLimits(open) {
    $('limits').hidden = !open;
    $('limitsBtn').setAttribute('aria-expanded', String(open));
    if (open) { fillLimits(S.state.governor.limits); loadNet(); powerCap(); $('limitsForm').vram_budget_gb.focus(); }
    else $('limitsBtn').focus();
  }

  // ---- run --------------------------------------------------------------------
  function renderRun() {
    const run = S.run;
    $('runEmpty').hidden = !!run;
    $('runBody').hidden = !run;
    if (!run) return;
    // Follow-ups carry a note for the models; show only what you typed.
    $('runTask').textContent = run.task.split('\n\n(This follows up')[0];
    $('runTermBtn').hidden = !!run.replay || ['merged', 'discarded'].includes(run.state);
    $('runState').textContent = (RUN_TEXT[run.state] || '') + (run.detail ? ` ${run.detail}` : '');
    renderSteps();
    const finished = ['done', 'failed', 'stopped'].includes(run.state);
    $('runFinished').hidden = !finished;
    $('reviewBtn').hidden = run.mode === 'ask';
    const gh = S.github && S.github.ok;
    $('prBtn').hidden = !(gh && finished && run.state === 'done' && run.mode !== 'ask' && run.worktree !== false && !run.closed && !run.prUrl);
    $('postReviewBtn').hidden = !(gh && run.state === 'done' && /^pr #/.test(run.source || '') && !run.posted);
    if (/^pr #/.test(run.source || '')) $('postReviewBtn').textContent = `Post on pull request ${run.source.slice(3)}`;
    $('prLink').hidden = !run.prUrl;
    if (run.prUrl) $('prLink').innerHTML = `Pull request: <a href="${esc(run.prUrl)}" target="_blank" rel="noopener">${esc(run.prUrl)}</a>`;
    if (finished) {
      $('runFinishedText').textContent = run.mode === 'ask'
        ? (run.state === 'done' ? 'Answered. Nothing in your project changed.' : `The question ${run.state === 'stopped' ? 'was stopped' : 'couldn’t be answered'}.`)
        : run.state === 'done'
        ? (run.worktree === false ? 'The run edited your files in place.' : 'All steps finished. The changes are on their own branch until you merge them.')
        : `The run ${run.state === 'stopped' ? 'was stopped' : 'failed'}. You can still review what it changed.`;
    }
    renderReceipt(run.receipt);
    $('planReview').hidden = run.state !== 'review';
    $('runAnswer').hidden = !run.answer;
    if (run.answer) $('runAnswerText').innerHTML = run.answer.split(/\n{2,}/).map(p => `<p>${esc(p)}</p>`).join('');
    $('teachForm').hidden = !finished;
    renderComposer();
  }

  // The composer: start a task, message a running one, or follow up a finished one.
  function renderComposer() {
    const run = S.run;
    const active = !!run && ACTIVE.includes(run.state);
    const canFollow = !!run && !active && run.mode !== 'ask' && run.worktree !== false && !run.closed && ['done', 'failed', 'stopped'].includes(run.state);
    $('followMode').hidden = !canFollow;
    if (!canFollow && S.pmode === 'follow') S.pmode = 'build';
    // Checking the plan first only applies to Plan.
    document.querySelectorAll('[data-pmode]').forEach(b => b.setAttribute('aria-checked', String(b.dataset.pmode === S.pmode)));
    $('promptOpts').hidden = active;
    $('reviewWrap').hidden = S.pmode !== 'plan';
    $('agentWrap').hidden = !(S.agents || []).some(a => a.mode !== 'subagent') || S.pmode !== 'build';
    $('attemptsWrap').hidden = S.pmode !== 'build';
    $('stopBtn').hidden = !active;
    $('runBtn').textContent = active ? 'Send' : S.pmode === 'ask' ? 'Ask' : S.pmode === 'follow' ? 'Follow up' : 'Start run';
    $('task').placeholder = active
      ? 'Tell the run something. Every later step will see it.'
      : S.pmode === 'ask' ? 'Ask about your project. Nothing gets changed.'
      : S.pmode === 'follow' ? 'What should change next? It continues from this run’s changes.'
      : S.pmode === 'plan' ? 'What should the brain plan and build? Paste or drop a screenshot to show what you mean.'
      : 'What should the agent build? Paste or drop a screenshot to show what you mean.';
  }

  // ---- several runs ------------------------------------------------------------------
  function renderRunTabs() {
    const runs = ((S.state && S.state.runs) || []).slice(-6).reverse();
    $('runTabs').hidden = runs.length < 2;
    $('runTabs').innerHTML = runs.map(r => `<li><button type="button" class="run-tab${r.id === S.runId ? ' on' : ''}" data-run="${esc(r.id)}" data-state="${esc(r.state)}" title="${esc(r.task)}">
      <span class="dot" aria-hidden="true"></span>${esc(r.task.split('\n\n(This follows up')[0].slice(0, 40))}<span class="visually-hidden">, ${esc(RUN_TEXT[r.state] || r.state)}</span></button></li>`).join('');
  }
  function showRun(id) {
    const r = ((S.state && S.state.runs) || []).find(x => x.id === id);
    if (!r) return;
    S.runId = r.id; S.routes = {}; S.looks = {}; S.tourneys = {};
    S.steps = new Map((r.steps || []).map(s => [s.id, s]));
    S.run = { id: r.id, task: r.task, state: r.state, mode: r.mode, receipt: r.receipt, worktree: r.worktree, steps: r.steps, source: r.source, answer: r.answer, quiet: !!r.quiet };
    $('activity').innerHTML = '';
    activity('a-note', '<b>Switched runs</b> New activity for this run shows here.');
    showScan();
    renderRun();
    renderRunTabs();
  }

  // ---- slash commands -------------------------------------------------------------
  function renderCmdList() {
    const v = $('task').value;
    const m = /^\/(\S*)$/.exec(v);
    const extra = S.github && S.github.ok ? [{ name: 'issue', mode: 'build', summary: 'Work on a GitHub issue: /issue 12' }, { name: 'pr', mode: 'ask', summary: 'Review a pull request: /pr 7' }] : [];
    const hits = m ? [...S.commands, ...extra].filter(c => c.name.startsWith(m[1].toLowerCase())) : [];
    $('cmdList').hidden = !hits.length;
    $('cmdList').innerHTML = hits.map((c, i) => `<li role="option" data-cmd="${esc(c.name)}" aria-selected="${i === 0}"><b>/${esc(c.name)}</b>${c.mode === 'ask' ? ' <span class="tag">question</span>' : ''} <span>${esc(c.summary)}</span></li>`).join('');
  }
  function useCmd(name) {
    $('task').value = `/${name} `;
    $('cmdList').hidden = true;
    $('task').focus();
  }

  // ---- scheduled tasks ----------------------------------------------------------------
  function renderSchedules(list) {
    S.schedules = list;
    $('schedList').innerHTML = list.length ? list.map((s, i) => `<li>
        <label class="check"><input type="checkbox" data-sched-on="${i}"${s.enabled ? ' checked' : ''}> <b>${esc(s.name)}</b></label>
        <p class="hint">${esc(s.at)} ${s.days.length ? esc(s.days.join(', ')) : 'every day'}${s.last ? `. Last ran ${esc(s.last)}` : ''}</p>
        <p class="sched-task">${esc(s.task)}</p>
        <div class="imp-row"><button class="btn btn-quiet" type="button" data-sched-run="${i}">Run now</button><button class="btn btn-quiet" type="button" data-sched-del="${i}">Remove</button></div>
      </li>`).join('') : '<li class="hint">No scheduled tasks yet.</li>';
  }
  async function saveSchedules(list) {
    const r = await tryApi('saveSchedules', list.map(({ last, ...s }) => s));
    if (r) renderSchedules(r);
    return !!r;
  }

  // ---- plan review ----------------------------------------------------------------
  const KINDS = ['code', 'reason', 'vision', 'fast'];
  function renderPlanReview(steps) {
    $('prSteps').innerHTML = steps.map(planRow).join('');
    $('prNotes').value = '';
  }
  function planRow(s) {
    s = s || { id: '', kind: 'code', goal: '', files: [] };
    return `<li class="pr-step" data-id="${esc(s.id)}">
      <label class="visually-hidden">Step goal</label>
      <textarea class="pr-goal" rows="2">${esc(s.goal)}</textarea>
      <div class="imp-row">
        <label class="visually-hidden">Kind of work</label>
        <select class="pr-kind">${KINDS.map(k => `<option value="${k}"${k === s.kind ? ' selected' : ''}>${esc(SKILL_NAMES[k] || k)}</option>`).join('')}</select>
        <label class="visually-hidden">Files</label>
        <input class="pr-files" type="text" value="${esc((s.files || []).join(', '))}" placeholder="Files (optional)">
        <button class="btn btn-quiet" type="button" data-pr-remove>Remove</button>
      </div>
    </li>`;
  }
  function editedPlan() {
    return [...document.querySelectorAll('.pr-step')].map(li => ({
      id: li.dataset.id || undefined,
      goal: li.querySelector('.pr-goal').value,
      kind: li.querySelector('.pr-kind').value,
      files: li.querySelector('.pr-files').value.split(',').map(f => f.trim()).filter(Boolean),
    })).filter(s => s.goal.trim());
  }

  // ---- offline mode ---------------------------------------------------------------------------
  function renderNet(r) {
    $('offlineOn').checked = !!r.offline;
    $('offlineBadge').hidden = !r.offline;
    const traffic = r.traffic.length
      ? `<ul class="net-list">${r.traffic.map(t => `<li class="${t.local ? 'ok' : 'out'}">${esc(t.host)} <span class="hint">${esc(t.what)}, ${t.count}×${t.local ? '' : ', outside your network'}</span></li>`).join('')}</ul>`
      : '<p class="hint">No connections yet this session.</p>';
    const backs = r.backends.map(b => `<li class="${b.local ? 'ok' : b.blocked ? 'blocked' : 'out'}">${esc(b.id)} <span class="hint">${esc(b.url)}${b.blocked ? ', blocked' : b.local ? ', in your network' : ', outside your network'}</span></li>`).join('');
    $('netReport').innerHTML = `<p class="net-verdict ${r.all_local ? 'ok' : 'out'}">${r.all_local ? 'Everything stayed inside your network.' : 'Some traffic can leave your network.'}</p>
      <h4 class="mini-title">Model servers</h4><ul class="net-list">${backs}</ul>
      <h4 class="mini-title">Connections this session</h4>${traffic}
      <p class="hint">Agent commands: ${r.commands_isolated ? 'run with networking off.' : 'not network-isolated here.'}</p>
      ${r.warnings.map(w => `<p class="hint net-warn">${esc(w)}</p>`).join('')}`;
  }
  function renderMachines(list) {
    if (!list) return;
    const local = list.find(m => m.id === 'local');
    $('machineList').innerHTML = list.map(m => {
      const pct = m.vram_gb ? Math.min(100, (m.used_gb || 0) / m.vram_gb * 100) : 0;
      const gpu = m.gpu && m.gpu.name ? m.gpu.name : (m.id === 'local' ? 'No NVIDIA GPU' : 'GPU unknown');
      const live = m.gpu && m.gpu.util_pct != null ? `, ${m.gpu.util_pct}% busy${m.gpu.temp_c != null ? ` at ${m.gpu.temp_c}°C` : ''}` : '';
      return `<li class="${m.online === false ? 'off' : 'on'}">
        <p><b>${esc(m.name || m.id)}</b> <span class="hint">${esc(gpu)}${live}${m.online === false ? '. Offline: ' + esc(m.error || 'not answering') : ''}</span></p>
        <div class="mbar"><span style="width:${pct.toFixed(0)}%"></span></div>
        <p class="hint">Ocadox is using ${(m.used_gb || 0).toFixed(1)} of ${(+m.vram_gb || 0).toFixed(1)} GB${m.models ? `. ${m.models.length} model${m.models.length === 1 ? '' : 's'}` : ''}</p>
        ${m.id === 'local' && list.length > 1 ? `<label class="field runs-on"><span>Models run on</span><select data-runs-on>
            ${[['both', 'This computer and my other machines'], ['elsewhere', 'Only my VPS or rented GPUs'], ['here', 'Only this computer']].map(([v, l]) => `<option value="${v}" ${m.models_run_on === v ? 'selected' : ''}>${l}</option>`).join('')}
          </select></label>
          <p class="hint">${m.models_run_on === 'elsewhere' ? "Your models run on your other machines, and this computer's GPU stays free. Your code stays here." : m.models_run_on === 'here' ? 'Your other machines are kept, but not used.' : 'The brain uses every machine, each for what it does best.'}</p>` : ''}
        ${m.id !== 'local' && local && local.models_run_on === 'both' ? `<label class="field speed"><span>Speed next to this computer</span><select data-speed="${esc(m.id)}">
          ${[[1, 'As fast'], [0.5, 'Half as fast'], [0.3, 'About a third'], [0.2, 'About a fifth (Tesla K80)'], [0.1, 'Much slower']].map(([v, l]) => `<option value="${v}" ${Math.abs((m.speed || 1) - v) < 0.01 ? 'selected' : ''}>${l}</option>`).join('')}
        </select></label>${(m.speed || 1) < 0.99 ? '<p class="hint">The brain gives it work while this computer\'s GPU is busy.</p>' : ''}` : ''}
        ${m.id !== 'local' ? `<button class="btn btn-quiet" type="button" data-rm-machine="${esc(m.id)}">Remove</button>` : ''}
      </li>`;
    }).join('');
  }

  // ---- VPS / rented GPU servers, set up and managed over SSH (vps.rs) ----
  const V = { list: [], logs: {}, status: {}, setupFor: '' };
  const vpsLocal = () => (window.Ocadox && Ocadox.isDesktop) || ['127.0.0.1', 'localhost'].includes(location.hostname);
  async function loadVps() {
    if (!vpsLocal()) { $('vpsBox').hidden = true; return; }
    const l = await vpsApi('vpsList');
    if (l) { V.list = l; renderVps(); }
  }
  function vpsLogHtml(id) {
    return (V.logs[id] || []).slice(-200).map(l => {
      const e = esc(l);
      return e.replace(/https:\/\/login\.tailscale\.com\/\S+/g, u => `<a href="${u}" target="_blank" rel="noopener">${u}</a>`);
    }).join('\n');
  }
  function renderVps() {
    $('vpsList').innerHTML = V.list.map(v => {
      const st = V.status[v.id];
      const setUp = !!v.node;
      const state = v.setting_up ? 'Setting up…' : setUp ? `Set up · Tailscale ${esc(v.tailscale)}${v.ocadox ? ' · Ocadox runs there all the time' : ''}` : 'Not set up yet';
      const svc = st && st.services ? Object.entries(st.services).map(([k, s]) => `<span>${esc(k)}</span><span class="${s === 'active' || s === 'running' ? 'ok' : 'bad'}">${esc(s)}</span><span><button class="btn btn-quiet" type="button" data-vps-restart="${esc(v.id)}" data-svc="${esc(k)}">Restart</button> <button class="btn btn-quiet" type="button" data-vps-logs="${esc(v.id)}" data-svc="${esc(k)}">Log</button></span>`).join('') : '';
      const models = st && st.models ? st.models.map(m => `<div>${esc(m.server)} · <b>${esc(m.name)}</b> ${esc(m.size || '')} <button class="btn btn-quiet" type="button" data-vps-rm-model="${esc(v.id)}" data-model="${esc(m.server === 'llamacpp' ? m.name + '.gguf' : m.name)}">Remove</button></div>`).join('') : '';
      return `<li class="vps-card" data-vps="${esc(v.id)}">
        <h4>${esc(v.id)} <span class="state">${esc(v.user)}@${esc(v.host)}${v.port !== 22 ? ':' + v.port : ''}</span></h4>
        <p class="state">${state}</p>
        <div class="row">
          <button class="btn ${setUp ? 'btn-quiet' : 'btn-hot'}" type="button" data-vps-setup="${esc(v.id)}" ${v.setting_up ? 'disabled' : ''}>${setUp ? 'Set up again' : 'Set it up'}</button>
          ${setUp ? `<button class="btn btn-quiet" type="button" data-vps-status="${esc(v.id)}">Status</button>` : ''}
          ${v.ocadox ? `<button class="btn btn-quiet" type="button" data-vps-push="${esc(v.id)}">Push this project</button><button class="btn btn-quiet" type="button" data-vps-pull="${esc(v.id)}">Pull from it</button>` : ''}
          ${setUp ? `<button class="btn btn-quiet" type="button" data-vps-update="${esc(v.id)}">Update Ocadox there</button><button class="btn btn-quiet" type="button" data-vps-reboot="${esc(v.id)}">Reboot</button>` : ''}
          <button class="btn btn-quiet" type="button" data-vps-remove="${esc(v.id)}">Remove</button>
        </div>
        ${st ? `<p class="state">GPU: ${esc(st.gpu || 'not found')} · Disk: ${esc(st.disk || '?')} · Ocadox there: ${esc(st.ocadox_version || 'not installed')}</p>
          ${st.gpu_trouble ? `<p class="state warn">${esc(st.gpu_trouble)}</p>` : ''}
          ${st.gpu_dropped ? `<p class="state warn">${esc(st.gpu_dropped)}</p>` : ''}
          ${svc ? `<div class="vps-svc">${svc}</div>` : ''}
          <div class="vps-models">${models || '<span class="state">No models yet.</span>'}</div>
          <form class="row" data-vps-pull-model="${esc(v.id)}"><label class="visually-hidden" for="vpm-${esc(v.id)}">Model to pull</label><input id="vpm-${esc(v.id)}" type="text" placeholder="qwen3:14b, or owner/repo/file.gguf" required><button class="btn btn-quiet" type="submit">Pull a model</button></form>` : ''}
        ${(V.logs[v.id] || []).length ? `<pre class="vps-log" aria-live="polite">${vpsLogHtml(v.id)}</pre>` : ''}
      </li>`;
    }).join('');
    for (const pre of $('vpsList').querySelectorAll('.vps-log')) pre.scrollTop = pre.scrollHeight;
  }
  function vpsEvent(e) {
    if (e.line != null) {
      (V.logs[e.id] = V.logs[e.id] || []).push(e.line);
      const card = $('vpsList').querySelector(`[data-vps="${CSS.escape(e.id)}"] .vps-log`);
      if (card) { card.innerHTML = vpsLogHtml(e.id); card.scrollTop = card.scrollHeight; } else renderVps();
      if (e.link) toast('Open the Tailscale link in the log to sign the server in.');
    }
    if (e.state) {
      (V.logs[e.id] = V.logs[e.id] || []).push(`— ${e.detail || e.state}`);
      if (e.state === 'done') { toast(e.detail || 'The server is set up.'); tryApi('machines').then(renderMachines); refreshSoon(); }
      if (e.state === 'failed') notice(e.detail || 'The setup stopped.');
      loadVps();
    }
  }
  // Like tryApi, but says what went wrong (a refused SSH key, an unreachable server).
  async function vpsApi(method, ...args) {
    try { return await api(method, ...args); }
    catch (e) { const m = e.message || String(e); $('vpsNote').textContent = m; toast(m); return null; }
  }
  async function vpsAction(fn, busyText) {
    $('vpsNote').textContent = busyText || '';
    const r = await fn();
    if (r) $('vpsNote').textContent = '';
    return r;
  }

  async function loadNet() {
    loadVps();
    tryApi('machines').then(renderMachines); const r = await tryApi('network'); if (r) renderNet(r); tryApi('phone').then(renderPhone); }
  function renderPhone(p) {
    if (!p) return;
    $('phoneBtn').textContent = p.on ? 'Turn off phone access' : 'Turn on phone access';
    $('phoneOut').hidden = !p.on;
    if (p.on) {
      $('phoneQr').innerHTML = p.qr || ''; $('phoneUrl').textContent = p.url;
      $('phoneAway').innerHTML = p.away
        ? `Away from home, over Tailscale: <code>${esc(p.away)}</code>. The Ocadox app picks this up from the code on its own.`
        : 'To use it away from home, install Tailscale on this computer and your phone, sign in to both, and open this again.';
    }
  }

  // ---- setup wizard ---------------------------------------------------------------------------
  async function openSetup() {
    if (!$('setup').open) $('setup').showModal();
    $('setupHw').textContent = 'Looking for your GPU and model servers…';
    const s = await tryApi('setupScan');
    if (!s) return;
    S.setup = s;
    $('setupHw').textContent = s.gpu && s.gpu.name ? `${s.gpu.name}, ${s.vram_gb} GB of VRAM, ${s.ram_gb} GB of RAM.` : `No NVIDIA GPU found, so models will run on the CPU or Apple GPU. Picking small ones.`;
    $('setupBackends').innerHTML = s.backends.length
      ? s.backends.map(b => `<li>${esc(b.kind)} at ${esc(b.url)}: ${b.models.length} model${b.models.length === 1 ? '' : 's'} downloaded</li>`).join('')
      : '<li>No model server is running. <a href="https://ollama.com/download" target="_blank" rel="noopener">Install Ollama</a>, start it, then press <b>Look again</b>.</li>';
    $('setupModelsPart').hidden = !s.backends.some(b => b.kind === 'ollama');
    powerCap();
    $('setupModels').innerHTML = s.lineup.map(m => `<li><label class="check"><input type="checkbox" checked data-setup="${esc(m.id)}" data-gb="${m.file_gb || 0}" data-pulled="${m.pulled}" data-name="${esc(m.model)}">
      <b>${esc(m.id)}</b> <span class="hint">${esc(m.model)}, ${(m.file_gb || 0).toFixed(1)} GB, best at ${esc(SKILL_NAMES[m.best] || m.best)}${m.resident ? ', always loaded' : ''}. ${m.pulled ? 'Downloaded.' : 'Needs downloading.'}</span></label></li>`).join('');
    setupTotal();
    if (s.demo) { $('setupGo').disabled = true; $('setupTotal').textContent = 'This is the demo. Start Ocadox without --demo to set up your real models.'; }
  }
  function setupTotal() {
    const boxes = [...document.querySelectorAll('[data-setup]')];
    const gb = boxes.filter(b => b.checked && b.dataset.pulled !== 'true').reduce((a, b) => a + +b.dataset.gb, 0);
    $('setupTotal').textContent = `${boxes.filter(b => b.checked).length} models. About ${gb.toFixed(1)} GB to download.`;
    $('setupGo').disabled = !boxes.some(b => b.checked) || (S.setup && S.setup.demo);
  }
  async function setupGo() {
    const boxes = [...document.querySelectorAll('[data-setup]')].filter(b => b.checked);
    $('setupGo').disabled = true;
    const r = await tryApi('setupApply', boxes.map(b => b.dataset.setup));
    if (!r) { $('setupGo').disabled = false; return; }
    toast(`Saved ${r.path}.`);
    const names = [...boxes.filter(b => b.dataset.pulled !== 'true').map(b => b.dataset.name), 'nomic-embed-text'];
    $('setupProgressPart').hidden = false;
    $('setupProgress').innerHTML = names.map(n => `<li><span>${esc(n)}</span> <progress max="100" value="0" data-pull="${esc(n)}"></progress></li>`).join('');
    await tryApi('pullModels', names);
  }
  function onPull(e) {
    if (e.model) {
      const bar = document.querySelector(`[data-pull="${CSS.escape(e.model)}"]`);
      if (bar) bar.value = e.pct || 0;
    }
    if (e.status === 'failed') toast(e.error || 'A download failed.');
    if (e.status === 'all-done') {
      $('setupCheckPart').hidden = false;
      $('setupCheck').innerHTML = '<p class="hint">Loading each model and asking it for two tool calls…</p>';
      tryApi('doctor', []);
      refresh();
    }
  }

  // ---- model doctor -----------------------------------------------------------------------
  const TOOL_TEXT = { clean: 'clean tool calls', 'needs repair': 'tool calls need repair', unreliable: 'unreliable tool calls', broken: 'can’t make tool calls' };
  function doctorBadge(id) {
    const r = S.doctor && S.doctor[id];
    if (!r) return '';
    const nat = r.native_tools === 'works' ? ', native tool calls work' : r.native_tools ? ', tools given as text' : '';
    if (r.ok) return `<p class="lobe-sub doc-ok">Checked: ${esc(TOOL_TEXT[r.tool_calls] || 'works')}${nat}${r.tok_s ? `, ${r.tok_s} tok/s` : ''}</p>`;
    return `<p class="lobe-sub doc-bad">${esc((r.problems || [])[0] || 'Has problems')}</p>`;
  }
  function renderDoctor(report) {
    S.doctor = {};
    for (const r of (report && report.models) || []) S.doctor[r.model] = r;
    const rows = ((report && report.models) || []).map(r => `<li class="${r.ok ? 'ok' : 'bad'}">
        <p><b>${esc(r.model)}</b> ${r.ok ? 'works' : 'needs attention'}</p>
        <p class="hint">${r.present === false ? 'Not available' : `${esc(TOOL_TEXT[r.tool_calls] || '')}. Context ${r.ctx.config.toLocaleString()}${r.ctx.server ? ` (server uses ${r.ctx.server.toLocaleString()})` : ''}${r.tok_s ? `. ${r.tok_s} tok/s` : ''}`}</p>
        ${[...(r.problems || []), ...(r.notes || [])].map(p => `<p class="doc-line">${esc(p)}</p>`).join('')}
      </li>`).join('');
    $('doctorOut').innerHTML = rows ? `<ul class="doctor-list">${rows}</ul>` : '';
    renderLobes && S.state && renderLobes();
  }
  function onDoctor(e) {
    if (e.state === 'running') { $('doctorBtn').disabled = true; $('doctorOut').innerHTML = '<p class="hint">Loading each model in turn and asking it for two tool calls…</p>'; }
    if (e.state === 'progress') { const p = document.createElement('p'); p.className = 'hint'; p.textContent = `${e.result.model}: ${e.result.ok ? 'works' : 'needs attention'}`; $('doctorOut').appendChild(p); }
    if (e.state === 'done') {
      $('doctorBtn').disabled = false; renderDoctor(e.report);
      if ($('setup').open) { $('setupCheck').innerHTML = $('doctorOut').innerHTML; $('setupTry').hidden = false; }
    }
    if (e.state === 'failed') { $('doctorBtn').disabled = false; $('doctorOut').innerHTML = `<p class="hint">${esc(e.error)}</p>`; }
  }

  // ---- code search ----------------------------------------------------------------------
  async function loadIndex() {
    tryApi('docsStatus').then(d => { if (d) $('docsInfo').textContent = d.packages ? `Library docs: ${d.packages} installed packages (${d.direct} you depend on directly), at the exact versions your lock files pin. Models look them up with the docs tool.` : 'Library docs: no installed packages found (Cargo.lock, package-lock.json, a .venv, composer.lock or go.mod).'; });
    const st = await tryApi('indexStatus');
    if (!st) return;
    const parsed = st.by_parser['tree-sitter'] || 0, regex = st.by_parser.regex || 0;
    $('indexInfo').textContent = `${st.files} files, ${st.symbols.toLocaleString()} definitions (${parsed} files read with a real parser${regex ? `, ${regex} with patterns` : ''}). ` +
      (st.embed_model ? `Searching by meaning with ${st.embed_model} plus keywords.` : 'Searching by keywords. Set search.embed_model to a local embedding model, like nomic-embed-text, to search by meaning too.');
  }

  // ---- project memory ---------------------------------------------------------------
  function renderLessons(list) {
    $('lessons').innerHTML = list.length
      ? list.map((l, i) => `<li><span>${esc(l)}</span><button class="btn btn-quiet" type="button" data-lesson="${i}">Forget</button></li>`).join('')
      : '<li class="hint">No lessons yet. Add one here, or from the box under a finished run.</li>';
  }
  async function loadMemory() {
    const [ins, les] = await Promise.all([tryApi('instructions'), tryApi('lessons')]);
    if (ins) $('instrFiles').textContent = ins.files.length
      ? `Every step reads ${ins.files.map(f => f.name).join(' and ')} from your project.`
      : 'No AGENTS.md in your project. Add one with your build, test and style rules, and every step will follow it. CLAUDE.md and .cursorrules work too.';
    if (les) renderLessons(les.lessons);
  }

  function money(cur, v) {
    if (v == null) return null;
    return cur + (v < 0.01 ? v.toFixed(4) : v.toFixed(2));
  }

  function renderReceipt(r) {
    const el = $('receipt');
    if (!r) { el.hidden = true; return; }
    const cur = r.currency || '$';
    const secs = Math.round(r.seconds || 0);
    const toks = (r.tokens_in || 0) + (r.tokens_out || 0);
    const local = r.cost != null ? `${money(cur, r.cost)} for ${r.kwh.toFixed(3)} kWh at ${cur}${r.price_per_kwh}/kWh` : 'No GPU power reading on this machine';
    el.innerHTML = `
      <dt>Time</dt><dd>${Math.floor(secs / 60)}m ${String(secs % 60).padStart(2, '0')}s</dd>
      <dt>Tokens</dt><dd>${toks.toLocaleString()} (${(r.tokens_out || 0).toLocaleString()} written)</dd>
      <dt>Electricity</dt><dd>${esc(local)}</dd>
      <dt>Same tokens via a cloud API</dt><dd class="save">${money(cur, r.cloud_cost)} at ${cur}${r.cloud_input_per_mtok} in / ${cur}${r.cloud_output_per_mtok} out per million</dd>`;
    el.hidden = false;
  }

  function tourneyHtml(t, stepId) {
    if (!t) return '';
    const entries = (t.entries || []).map(e => `<li>${esc(e.model)}: ${e.finished ? 'finished' : 'didn\'t finish'}${e.passed === true ? ', checks pass' : e.passed === false ? ', checks fail' : ''}, +${e.added} −${e.removed}</li>`).join('');
    const choosing = t.choose && !t.winner;
    const pages = (t.pages || []).map(p => `<li class="t-page${t.winnerN === p.n ? ' won' : ''}">
        <button type="button" class="look-img" data-pick-open="${esc(stepId)}" aria-label="Compare the pages larger"><img src="${p.image}" alt="Page ${p.n}, built by ${esc(p.model)}"></button>
        <span>${p.n}. ${esc(p.model)}, <b>${Math.round(p.score)}</b>/100</span></li>`).join('');
    return `<div class="tourney">Tournament between ${t.models.map(esc).join(', ')}${t.winner ? `. <b>${esc(t.winner)} won</b>: ${esc(t.why)}` : '…'}
      ${pages ? `<ul class="t-pages">${pages}</ul>` : ''}
      ${choosing ? `<button type="button" class="btn btn-hot" data-pick-open="${esc(stepId)}">Pick the page</button>` : ''}
      ${entries ? `<ul>${entries}</ul>` : ''}</div>`;
  }

  function openPicker(stepId) {
    const t = S.tourneys[stepId];
    if (!t || !t.pages) return;
    const choosing = t.choose && !t.winner;
    $('pickerTitle').textContent = choosing ? 'Which page should win?' : 'The pages in this tournament';
    $('pickerWhy').textContent = `${t.reviewer} suggests page ${t.suggested}: ${t.reviewWhy}`;
    $('pickerClose').textContent = choosing ? 'Decide later' : 'Close';
    $('pickerPages').innerHTML = t.pages.map(p => `<li class="${p.n === t.suggested ? 'suggested' : ''}">
        <img src="${p.image}" alt="Page ${p.n}, built by ${esc(p.model)}">
        <p>Page ${p.n}: ${esc(p.model)}. ${Math.round(p.score)}/100${p.n === t.suggested ? ', suggested' : ''}</p>
        ${choosing ? `<button type="button" class="btn${p.n === t.suggested ? ' btn-hot' : ''}" data-pick="${p.n}" data-step="${esc(stepId)}">Keep page ${p.n}</button>` : ''}
      </li>`).join('');
    if (!$('picker').open) $('picker').showModal();
  }

  function renderSteps() {
    $('steps').innerHTML = [...S.steps.values()].map(s => {
      const route = S.routes[s.id];
      const kind = SKILL_NAMES[s.kind] || s.kind;
      return `<li class="step" data-status="${s.status}">
        <p class="step-goal">${esc(s.goal)}</p>
        <p class="step-meta">${kind}${s.model ? ` → <b>${esc(s.model)}</b>${s.adapter ? ' + ' + esc(s.adapter) : ''}` : ''}${s.files && s.files.length ? `. ${s.files.map(esc).join(', ')}` : ''}</p>
        ${s.summary ? `<p class="step-summary">${esc(s.summary)}</p>` : ''}
        ${tourneyHtml(S.tourneys[s.id], s.id)}
        ${lookHtml(S.looks[s.id])}
        ${route ? `<details><summary>Why ${esc(route.model)}</summary>${esc(route.reason)}.
          ${route.candidates.length ? `<ul class="cands">${route.candidates.map(c => `<li>${esc(c.model)}: ${c.score} (${esc(c.note)})</li>`).join('')}</ul>` : ''}</details>` : ''}
      </li>`;
    }).join('');
  }

  function lookHtml(look) {
    if (!look) return '';
    const score = typeof look.score === 'number' ? ` Looks ${Math.round(look.score)}/100.` : '';
    const verdict = (look.ok
      ? `${esc(look.model)} looked at it and found no problems.`
      : `${esc(look.model)} found ${look.issues.length} problem${look.issues.length === 1 ? '' : 's'} (round ${look.round}).`) + score;
    return `<figure class="look">
      ${look.image ? `<button type="button" class="look-img" data-look="${esc(look.stepId)}" aria-label="Show this screenshot larger"><img src="${look.image}" alt="Screenshot of the page after ${esc(look.stepId)}"></button>` : ''}
      <figcaption>${verdict}${look.issues.length ? `<ul>${look.issues.map(i => `<li>${esc(i.problem)}</li>`).join('')}</ul>` : ''}
        ${(look.flows || []).map(f => `<p class="look-flow">${esc(f)}</p>`).join('')}
        ${(look.console || []).length ? `<details class="look-console"><summary>${look.console.length} console error${look.console.length === 1 ? '' : 's'}</summary><ul>${look.console.map(c => `<li>${esc(c)}</li>`).join('')}</ul></details>` : ''}</figcaption>
    </figure>`;
  }

  // Quiet runs show only their result: no step-by-step activity, no live text.
  const quietRun = () => !!(S.run && S.run.quiet && ACTIVE.includes(S.run.state));
  function activity(cls, html, force) {
    if (quietRun() && !force) return;
    const li = document.createElement('li');
    li.className = cls; li.innerHTML = html;
    const list = $('activity');
    list.prepend(li);
    while (list.children.length > 150) list.lastChild.remove();
  }

  function setModel(id, state) {
    if (!id) return;
    S.modelState[id] = state;
    Scan.setState(id, state);
    const li = document.querySelector(`.lobe .lobe-name`) && [...document.querySelectorAll('.lobe')].find(el => el.querySelector('.lobe-name').textContent === id);
    if (li) { li.dataset.state = state; li.querySelector('.lobe-state').textContent = STATE_TEXT[state]; }
  }

  // ---- events -------------------------------------------------------------------
  function onEvent(e) {
    if (e.type === 'run' && e.replay) S.replays.add(e.runId);
    if (e.runId && S.replays.has(e.runId)) return;
    switch (e.type) {
      case 'hw':
        if (S.state) { S.state.hw = e.sample; renderVitals(e.sample, S.state.vram); }
        break;
      case 'machines-hw':
        renderRemote(e.machines);
        break;
      case 'governor':
      case 'availability':
        refreshSoon();
        break;
      case 'model':
        if (e.state === 'loading') setModel(e.id, 'loading');
        else if (e.state === 'resident' || e.state === 'adapter') { if (S.modelState[e.id] !== 'working') setModel(e.id, 'resident'); }
        else if (e.state === 'unloaded') setModel(e.id, 'unloaded');
        refreshSoon();
        break;
      case 'run':
        S.quietRuns = S.quietRuns || new Set();
        if (e.quiet) S.quietRuns.add(e.runId);
        if (e.runId !== S.runId) {
          renderRunTabs();
          // Another run (scheduled, queued, parallel): don't pull the view away from an active one.
          if (!e.task || e.replay || (S.run && ACTIVE.includes(S.run.state) && S.runId)) { refreshSoon(); break; }
          S.runId = e.runId; S.steps = new Map(); S.routes = {}; S.looks = {}; S.tourneys = {};
          S.run = { id: e.runId, task: e.task, state: e.state, steps: [], mode: e.mode, source: e.source, quiet: !!e.quiet };
          $('activity').innerHTML = '';
          showScan();
        }
        S.run.state = e.state; S.run.detail = e.detail || '';
        if (e.quiet !== undefined) S.run.quiet = !!e.quiet;
        if (e.task) S.run.task = e.task;
        if (!ACTIVE.includes(e.state)) {
          for (const [id, st] of Object.entries(S.modelState)) if (st === 'working') setModel(id, 'resident');
          $('streamBox').hidden = true;
          $('scanActive').innerHTML = '';
        }
        if (e.state === 'failed' && e.detail) activity('a-error', `<b>Run failed</b> ${esc(e.detail)}`);
        if (['done', 'failed', 'review'].includes(e.state)) {
          const task = (e.task || (S.run && S.run.id === e.runId && S.run.task) || '').split('\n')[0];
          phoneNotify(`run:${e.runId}:${e.state}`, e.state === 'done' ? 'Ocadox finished a task' : e.state === 'failed' ? 'An Ocadox task stopped with an error' : 'Ocadox is waiting for you', task);
        }
        renderRun();
        refreshSoon();
        break;
      case 'plan':
        if (e.runId !== S.runId) break;
        S.steps = new Map(e.steps.map(s => [s.id, { ...(S.steps.get(s.id) || {}), ...s }]));
        if (S.planner) setModel(S.planner, 'resident');
        renderSteps();
        break;
      case 'step': {
        if (e.runId !== S.runId) break;
        const prev = S.steps.get(e.step.id);
        S.steps.set(e.step.id, e.step);
        if (e.step.status === 'working') {
          setModel(e.step.model, 'working');
          showStream(e.step.id, e.step.model, e.step.goal);
        }
        if ((e.step.status === 'done' || e.step.status === 'failed') && prev && prev.status === 'working') {
          setModel(e.step.model, 'resident');
        }
        if (e.step.status === 'failed') activity('a-fail', `<b>${esc(e.step.id)} failed</b> ${esc(e.step.summary)}`);
        renderSteps();
        break;
      }
      case 'oauth':
        // A browser sign-in started: a link in case the browser didn't open.
        $('oauthNote').innerHTML = `Sign in to ${esc(e.name)} in your browser. If it didn't open, <a href="${esc(e.url)}" target="_blank" rel="noopener">open the sign-in page</a>.`;
        break;
      case 'route':
        if (e.runId !== S.runId) break;
        // Voices, music and sounds: the engine the brain picked, and why.
        if (['voice', 'music', 'sound'].includes(e.kind)) { activity('a-note', `<b>Using</b> ${esc(e.reason)}`); break; }
        S.routes[e.stepId] = e;
        if (e.stepId === 'plan') {
          S.planner = e.model;
          setModel(e.model, 'working');
          showStream('plan', e.model, 'Planning the steps');
        } else {
          Scan.pulse(S.planner, e.model);
        }
        activity('a-route', `<b>${esc(e.stepId)} → ${esc(e.model)}</b> ${esc(e.reason)}`);
        renderSteps();
        break;
      case 'token':
        if (e.runId !== S.runId) break;
        if (S.streamStep !== e.stepId) showStream(e.stepId, e.model, '');
        appendStream(e.text);
        break;
      case 'tool':
        if (e.runId !== S.runId) break;
        activity(e.ok ? 'a-tool' : 'a-fail', `<b>${esc(e.tool)}</b> ${esc(summarizeArgs(e.args))}${e.ok ? '' : ' failed: ' + esc(e.result)}`);
        appendStream('\n');
        break;
      case 'repair':
        Scan.spark(e.model);
        activity('a-repair', `<b>${e.fixed ? 'Auto-fixed' : 'Asked to retry'}</b> ${esc(e.model)}: ${esc(e.error)}`);
        break;
      case 'stuck':
        if (e.runId !== S.runId) break;
        activity(e.stopped ? 'a-fail' : 'a-repair', `<b>${e.stopped ? 'Stopped a loop' : 'Going in circles'}</b> ${esc(e.model)}: ${esc(e.text)}`);
        break;
      case 'diagnostics':
        if (e.runId !== S.runId || e.ok) break;
        activity('a-repair', `<b>Errors after edit</b> ${esc(e.file)}: sent back to the model`);
        break;
      case 'hook':
        if (e.runId !== S.runId) break;
        activity(e.ok ? 'a-note' : 'a-fail', `<b>Hook ${e.ok ? 'ran' : 'failed'}</b> ${esc(e.command)}`);
        break;
      case 'schedule':
        notice(`Scheduled task “${e.name}” started.`);
        refreshSoon();
        break;
      case 'plan-review':
        if (e.runId !== S.runId) break;
        renderPlanReview(e.steps);
        activity('a-note', '<b>Plan ready</b> Check it and start when you’re happy.');
        break;
      case 'answer':
        if (e.runId !== S.runId || !S.run) break;
        S.run.answer = e.text;
        renderRun();
        break;
      case 'receipt':
        if (e.runId !== S.runId || !S.run) break;
        S.run.receipt = e.receipt;
        renderRun();
        break;
      case 'tournament': {
        if (e.runId !== S.runId) break;
        const t = S.tourneys[e.stepId] || (S.tourneys[e.stepId] = { models: [], entries: [] });
        if (e.state === 'start') { t.models = e.models; activity('a-route', e.best_of ? `<b>Best of ${e.models.length}</b> attempts by ${esc(e.models.join(', '))}` : `<b>Tournament for ${esc(e.stepId)}</b> ${esc(e.models.join(' vs '))}`); }
        if (e.state === 'entry') t.entries.push(e.entry);
        if (e.state === 'pages') {
          Object.assign(t, { pages: e.pages, choose: e.choose, suggested: e.suggested, reviewer: e.reviewer, reviewWhy: e.why });
          activity('a-note', `<b>Compared ${e.pages.length} pages</b> ${esc(e.reviewer)} scored them ${e.pages.map(p => Math.round(p.score)).join(', ')}${e.choose ? '. Your pick.' : ''}`);
          if (e.choose) { renderSteps(); openPicker(e.stepId); }
        }
        if (e.state === 'winner') {
          t.winner = e.model; t.why = e.why;
          const won = (t.pages || []).find(p => p.model === e.model);
          t.winnerN = won ? won.n : null;
          if ($('picker').open) $('picker').close();
          activity('a-pass', `<b>${esc(e.model)} won ${esc(e.stepId)}</b> ${esc(e.why)}`);
        }
        renderSteps();
        break;
      }
      case 'doubt':
        if (e.runId !== S.runId) break;
        activity('a-repair', `<b>Unsure</b> ${esc(e.model)} flagged ${e.lines.length} line${e.lines.length === 1 ? '' : 's'} in ${esc(e.path)} for a second look`);
        break;
      case 'cache':
        activity('a-note', `<b>${e.action === 'restored' ? 'Restored' : 'Saved'}</b> ${esc(e.model)}'s project context${e.action === 'restored' ? ', so it skipped re-reading the repo' : ' for next time'}`);
        break;
      case 'doctor':
        onDoctor(e);
        break;
      case 'pull':
        onPull(e);
        break;
      case 'config':
        refresh();
        break;
      case 'bench':
        onBench(e);
        break;
      case 'night':
        onNight(e);
        break;
      case 'look':
        if (e.runId !== S.runId) break;
        S.looks[e.stepId] = e;
        activity(e.ok ? 'a-pass' : 'a-repair', `<b>${e.ok ? 'Looks right' : `Saw ${e.issues.length} problem${e.issues.length === 1 ? '' : 's'}`}</b> ${esc(e.model)} looked at ${esc(e.stepId)} (round ${e.round}${typeof e.score === 'number' ? `, ${Math.round(e.score)}/100` : ''})${e.issues.length ? ': ' + esc(e.issues.map(i => i.problem).join(' ')) : '.'}`);
        renderSteps();
        break;
      case 'check':
        agentShellEvent({ runId: e.runId, command: e.command, label: 'check', output: e.output, seconds: null, ok: e.ok });
        activity(e.ok ? 'a-pass' : 'a-fail', `<b>Check ${e.ok ? 'passed' : 'failed'}</b> ${esc(e.command)}${e.ok ? '' : '<br>' + esc(e.output.slice(-300))}`);
        break;
      case 'term':
        termEvent(e);
        break;
      case 'pty':
        ptyEvent(e);
        break;
      case 'agentShell':
        agentShellEvent(e);
        break;
      case 'app-update':
        $('updateBtn').hidden = false;
        $('updateBtn').textContent = `Update to ${e.version}`;
        $('updateBtn').title = e.notes || `You have ${e.current}.`;
        break;
      case 'skill':
        if (e.runId === S.runId) activity('a-note', `<b>Loaded the ${esc(e.name)} skill</b>${e.file ? ` (${esc(e.file)})` : ''}`);
        break;
      case 'media':
        onMedia(e);
        break;
      case 'quiet-done': {
        if (S.quietRuns) S.quietRuns.delete(e.runId);
        const files = e.files ? ` Changed ${e.files} file${e.files === 1 ? '' : 's'} (+${e.added} −${e.removed}).` : '';
        const checks = e.checked ? (e.state === 'done' ? ' Checks passed.' : ' Checks didn’t pass.') : ' No checks were run.';
        const skipped = (e.skipped || []).length ? ` Skipped, because they need approval: ${e.skipped.join('; ')}.` : '';
        const head = e.state === 'done' ? 'Done' : e.state === 'stopped' ? 'Stopped' : 'Didn’t finish';
        toast(`${head}: ${e.task}.${files}${checks}${skipped}`);
        if (e.runId === S.runId) activity(e.state === 'done' ? 'a-pass' : 'a-fail', `<b>${head}</b>${esc(files + checks)}${e.error && e.state !== 'done' ? '<br>' + esc(e.error) : ''}${skipped ? '<br>' + esc(skipped) : ''}`, true);
        break;
      }
      case 'spill':
        notice(e.text);
        refresh();
        break;
      case 'benchmark':
        onBenchmark(e);
        break;
      case 'todos':
        if (e.todos && e.todos.length) activity('a-note', `<b>To do</b> ${e.todos.map(t => `${t.status === 'completed' ? '✓' : t.status === 'in_progress' ? '▸' : '·'} ${esc(t.content)}`).join('  ')}`);
        break;
      case 'helper':
        activity('a-note', `<b>${esc(e.caller || 'The agent')} asked ${esc(e.model)}</b> (${esc(e.lobe)}): ${esc(e.question)}`);
        break;
      case 'note':
        activity(e.from === 'you' ? 'a-you' : 'a-note', `<b>${e.from === 'you' ? 'You' : 'Note'}</b> ${esc(e.text)}`);
        break;
      case 'log':
        if (e.level !== 'info') activity('a-error', `<b>${esc(e.level)}</b> ${esc(e.text)}`);
        if (e.level === 'error') notice(e.text);
        break;
      case 'vps':
        vpsEvent(e);
        break;
      case 'approval':
        phoneNotify(`approval:${e.id}`, 'Ocadox wants to run a command', e.command);
        showApproval(e);
        break;
      case 'approval-done':
        if (S.pendingApproval && S.pendingApproval.id === e.id) hideApproval();
        break;
    }
  }

  function summarizeArgs(a) {
    if (!a || typeof a !== 'object') return '';
    return a.path || a.command || a.pattern || a.text || a.summary || JSON.stringify(a).slice(0, 80);
  }

  function showStream(stepId, model, goal) {
    if (quietRun()) return;
    S.streamStep = stepId;
    $('streamBox').hidden = false;
    $('streamHead').textContent = `${model} on ${stepId}${goal ? ': ' + (goal.length > 140 ? goal.slice(0, 138) + '…' : goal) : ''}`;
    $('streamText').textContent = '';
    const short = (goal || '').length > 90 ? goal.slice(0, 88).trimEnd() + '…' : (goal || '');
    $('scanActive').innerHTML = `<b>${esc(model)}</b>${esc(short)}`;
  }

  function appendStream(t) {
    if (quietRun()) return;
    const el = $('streamText');
    el.textContent = (el.textContent + t).slice(-5000);
    el.scrollTop = el.scrollHeight;
  }

  // ---- approvals ----------------------------------------------------------------
  // In the Ocadox phone app: a notification when a task finishes, fails, or
  // needs you. Events from before the page opened (replayed on connect) are
  // only noted, so nothing old pops up.
  const PN = { quietUntil: Date.now() + 4000, seen: new Set() };
  function phoneNotify(key, title, body) {
    if (!(window.Ocadox && Ocadox.isPhoneApp) || PN.seen.has(key)) return;
    PN.seen.add(key);
    if (Date.now() < PN.quietUntil) return;
    Ocadox.notify(title, (body || '').slice(0, 140));
  }

  function showApproval(p) {
    S.pendingApproval = p;
    $('approvalCmd').textContent = p.command;
    $('alwaysBtn').textContent = `Always allow ${p.command.trim().split(/\s+/)[0]}`;
    $('approval').hidden = false;
    $('allowBtn').focus();
  }
  function hideApproval() { S.pendingApproval = null; $('approval').hidden = true; }
  async function answer(allow, always) {
    const p = S.pendingApproval;
    if (!p) return;
    hideApproval();
    await api('approve', p.id, allow, !!always);
  }

  // ---- changes ------------------------------------------------------------------
  function showScan() { $('changesView').hidden = true; $('scanView').hidden = false; }

  async function showChanges() {
    if (!S.runId) return;
    $('scanView').hidden = true; $('changesView').hidden = false;
    $('diff').textContent = 'Loading…';
    const r = await api('diff', S.runId);
    renderDiff(r.diff, r.doubts);
  }

  function renderDiff(diff, doubts) {
    doubts = doubts || S.lastDoubts || {};
    S.lastDoubts = doubts;
    let anyDoubt = false;
    const run = S.run || {};
    $('changesNote').textContent = run.worktree === false
      ? 'This run edited your files directly, so there is nothing to merge.'
      : 'Merging stages the changes in your project without committing, so you can review them in your usual tools.';
    if (!diff || !diff.trim()) { $('diff').innerHTML = '<p class="changes-note">No changes.</p>'; return; }
    const files = diff.split(/^diff --git /m).filter(Boolean);
    const pickable = run.worktree !== false && !run.closed;
    $('diff').innerHTML = files.map(f => {
      const lines = f.split('\n');
      const name = (lines[0].match(/ b\/(.+)$/) || [, lines[0]])[1];
      const unsure = new Set((doubts[name] || []).map(t => t.trim()));
      const whole = lines.some(l => /^(new file mode|deleted file mode|rename |Binary files)/.test(l));
      const line = l => {
        let cls = l.startsWith('+') ? 'd-add' : l.startsWith('-') ? 'd-del' : '';
        if (l.startsWith('+') && unsure.has(l.slice(1).trim())) { cls += ' d-doubt'; anyDoubt = true; }
        return `<span class="${cls}"${cls.includes('d-doubt') ? ' title="The model was unsure about this line"' : ''}>${esc(l) || ' '}</span>`;
      };
      // One block per hunk, each with its own "keep" box, numbered like the server counts them.
      const blocks = [];
      let cur = null;
      for (const l of lines.slice(1)) {
        if (/^(index |--- |\+\+\+ |new file mode|deleted file mode|similarity |rename )/.test(l)) continue;
        if (l.startsWith('@@')) { cur = { head: l, body: [] }; blocks.push(cur); continue; }
        if (cur) cur.body.push(l);
      }
      const box = (i, label) => pickable ? `<label class="keep"><input type="checkbox" checked data-hunk="${esc(name)}" data-i="${i}"> ${label}</label>` : '';
      const html = blocks.map((b, i) => `<div class="hunk">${whole ? '' : box(i, 'Keep')}<pre><span class="d-hunk">${esc(b.head)}</span>${b.body.map(line).join('')}</pre></div>`).join('');
      return `<section class="diff-file"><h4>${esc(name)}${whole ? box(0, whole && lines.some(l => l.startsWith('deleted file')) ? 'Delete this file' : 'Keep this file') : ''}</h4>${html}</section>`;
    }).join('');
    $('doubtLegend').hidden = !anyDoubt;
    updateMergeLabel();
  }

  function pickedHunks() {
    const all = [...document.querySelectorAll('#diff [data-hunk]')];
    return { all: all.length, picked: all.filter(b => b.checked).map(b => [b.dataset.hunk, +b.dataset.i]) };
  }
  function updateMergeLabel() {
    const { all, picked } = pickedHunks();
    $('mergeBtn').textContent = !all || picked.length === all ? 'Merge into project' : `Merge ${picked.length} of ${all} changes`;
    $('mergeBtn').disabled = all > 0 && picked.length === 0;
  }

  // ---- improve drawer -------------------------------------------------------------
  function openImprove(open) {
    $('improve').hidden = !open;
    $('improveBtn').setAttribute('aria-expanded', String(open));
    if (open) {
      $('limits').hidden = true;
      const t = S.state.tournament || {};
      $('tEnabled').checked = !!t.enabled;
      $('tFixes').checked = !!t.only_fixes;
      $('tSize').value = t.size || 3;
      $('tVisual').checked = t.visual !== false;
      $('tPick').checked = t.pick === 'you';
      loadDesign();
      loadMemory();
      loadIndex();
      tryApi('schedules').then(r => r && renderSchedules(r));
      $('parRuns').value = S.state.parallel_runs || 1;
      $('oPar').textContent = $('parRuns').value;
      $('oTSize').textContent = $('tSize').value;
      const n = S.state.replayable_tasks || 0;
      $('replayCount').textContent = n ? `${n} task${n === 1 ? '' : 's'} logged so far.` : 'No finished tasks yet; each one you finish becomes a test.';
      loadNight(); loadCompare(); loadAgents(); loadSkills(); loadBenchmark(); loadMedia();
      api('benchLatest').then(r => { if (r) renderBoard(r); });
      $('improveClose').focus();
    } else {
      $('improveBtn').focus();
    }
  }

  function renderBoard(report) {
    const looks = (report.models || []).some(m => m.look != null);
    const rows = (report.models || []).map(m => `<tr><td>${esc(m.model)}</td><td class="num">${m.score.toFixed(1)}</td>${looks ? `<td class="num">${m.look != null ? Math.round(m.look) : '–'}</td>` : ''}<td class="num">${m.passed}/${report.tasks}</td><td class="num">${m.first_try}</td><td class="num">${Math.round(m.avg_seconds)}s</td></tr>`).join('');
    $('benchOut').innerHTML = `<table class="board-table"><thead><tr><th>${esc(SKILL_NAMES[report.skill] || report.skill)} on ${report.tasks} of your tasks</th><th class="num">Score</th>${looks ? '<th class="num">Looks</th>' : ''}<th class="num">Passed</th><th class="num">First try</th><th class="num">Avg time</th></tr></thead><tbody>${rows}</tbody></table>
      <div class="imp-row"><button class="btn" id="benchApplyBtn" type="button">Use these scores for routing</button></div>`;
    $('benchApplyBtn').addEventListener('click', async () => { await api('benchApply'); toast('Routing now uses your leaderboard scores.'); refresh(); });
  }

  function onBench(e) {
    if (e.state === 'running') { $('benchOut').innerHTML = `<p class="hint">Replaying your tasks with ${esc(e.models.join(', '))}…</p>`; $('benchBtn').disabled = true; }
    if (e.state === 'progress') {
      const p = document.createElement('p'); p.className = 'hint';
      p.textContent = `${e.model}, task ${e.index + 1}: ${e.result.state === 'done' ? (e.result.score >= 1 ? 'passed first try' : 'passed after fixes') : 'failed'}`;
      $('benchOut').appendChild(p);
    }
    if (e.state === 'done') { renderBoard(e.report); $('benchBtn').disabled = false; refreshSoon(); }
    if (e.state === 'failed') { $('benchOut').innerHTML = `<p class="hint">${esc(e.error)}</p>`; $('benchBtn').disabled = false; }
  }

  // ---- design brief -------------------------------------------------------------------
  function renderDesign(d) {
    S.design = d;
    if (document.activeElement !== $('designText')) $('designText').value = d.text;
    $('designWhere').textContent = d.shared ? 'Saved in DESIGN.md, so it goes in your repo.' : 'Saved in .ocadox/design.md. Create DESIGN.md in your project to share it.';
    $('designImages').innerHTML = d.images.map(i => `<li><img src="${i.url}" alt="Style reference ${esc(i.name)}"><button type="button" class="btn btn-quiet" data-remove-ref="${esc(i.name)}">Remove ${esc(i.name)}</button></li>`).join('');
    const full = d.images.length >= d.max_images;
    $('designAdd').hidden = full;
  }

  async function loadDesign() {
    const d = await api('design');
    if (d) renderDesign(d);
  }

  // ---- terminal pane ---------------------------------------------------------------------
  // `early`: commands so quick they ended before startTerm returned their id.
  const T = { id: null, history: [], at: -1, style: '', early: {} };
  const ANSI = ['#1d1b16', '#e8412f', '#7fd49a', '#ffe45c', '#4fa3e0', '#c78bf0', '#5fd4d4', '#ece6d8'];
  const BRIGHT = ['#6b7299', '#ff7a66', '#a6f0b8', '#fff08a', '#8cc8f5', '#e0b0ff', '#8ff0f0', '#ffffff'];
  function sgr(codes, st) {
    const c = codes.split(';').map(Number);
    for (let i = 0; i < c.length; i++) {
      const n = c[i] || 0;
      if (n === 0) Object.assign(st, { fg: null, bold: false, dim: false });
      else if (n === 1) st.bold = true;
      else if (n === 2) st.dim = true;
      else if (n === 22) { st.bold = false; st.dim = false; }
      else if (n >= 30 && n <= 37) st.fg = ANSI[n - 30];
      else if (n >= 90 && n <= 97) st.fg = BRIGHT[n - 90];
      else if (n === 39) st.fg = null;
      else if (n === 38 && c[i + 1] === 5) { const k = c[i + 2]; st.fg = k < 8 ? ANSI[k] : k < 16 ? BRIGHT[k - 8] : null; i += 2; }
      else if (n === 38 && c[i + 1] === 2) { st.fg = `rgb(${c[i + 2]},${c[i + 3]},${c[i + 4]})`; i += 4; }
    }
  }
  T.st = { fg: null, bold: false, dim: false };
  function termWrite(text, cls) {
    const out = $('termOut');
    const atEnd = out.scrollHeight - out.scrollTop - out.clientHeight < 40;
    // A bare \r (progress bars) rewrites the line: keep only what comes after the last one.
    text = text.split('\n').map(l => { const k = l.lastIndexOf('\r'); return k >= 0 && k < l.length - 1 ? l.slice(k + 1) : l.replace(/\r$/, ''); }).join('\n');
    const re = /\x1b\[([0-9;?]*)([A-Za-z])|\x1b\][^\x07]*\x07/g;
    let last = 0, m;
    const push = s => {
      if (!s) return;
      const span = document.createElement('span');
      if (cls) span.className = cls;
      if (T.st.fg) span.style.color = T.st.fg;
      if (T.st.bold) span.style.fontWeight = '700';
      if (T.st.dim) span.style.opacity = '.7';
      span.textContent = s;
      out.appendChild(span);
    };
    while ((m = re.exec(text))) {
      push(text.slice(last, m.index));
      if (m[2] === 'm') sgr(m[1], T.st);
      last = re.lastIndex;
    }
    push(text.slice(last));
    // Keep the pane light: drop the oldest output past ~4000 pieces.
    while (out.childNodes.length > 4000) out.removeChild(out.firstChild);
    if (atEnd) out.scrollTop = out.scrollHeight;
  }
  function termEvent(e) {
    if (e.start != null) { termWrite(`\n$ ${e.start}\n`, 'term-cmd'); return; }
    if (e.data) { termWrite(e.data, e.stream === 'err' ? 'term-err' : ''); return; }
    if ('exit' in e && e.id !== T.id) { T.early[e.id] = e; return; }
    if ('exit' in e && e.id === T.id) {
      T.id = null;
      T.st = { fg: null, bold: false, dim: false };
      $('termStatus').textContent = e.exit === 0 ? `Done in ${e.seconds}s` : e.exit == null ? 'Stopped' : `Exited with ${e.exit} after ${e.seconds}s`;
      $('termPrompt').textContent = '$';
      $('termCmd').placeholder = 'git status, cargo test, npm run dev…';
    }
  }
  function toggleTerm(show) {
    const open = show != null ? show : $('term').hidden;
    $('term').hidden = !open;
    $('termBtn').setAttribute('aria-expanded', String(open));
    if (open) {
      const sel = $('termWhere'), cur = sel.value;
      const runs = (S.state && S.state.runs || []).filter(r => r.root && !['merged', 'discarded'].includes(r.state) && !r.replay);
      sel.innerHTML = '<option value="">In your project</option>' + runs.slice(-5).reverse().map(r => `<option value="${esc(r.id)}">In the run “${esc(r.task.split('\n')[0].slice(0, 40))}”</option>`).join('');
      sel.value = [...sel.options].some(o => o.value === cur) ? cur : '';
      if (P.on && P.tabs.get(P.on)) requestAnimationFrame(() => { ptyFit(P.tabs.get(P.on)); P.tabs.get(P.on).term.focus(); });
      else $('termCmd').focus();
    }
  }

  // Real terminals (tabs beside "Commands"). xterm.js only loads the first
  // time one opens, so the app is exactly as before until then.
  const P = { tabs: new Map(), on: '', loading: null, early: {} };
  function loadXterm() {
    if (window.Terminal && window.FitAddon) return Promise.resolve();
    if (P.loading) return P.loading;
    const css = document.createElement('link');
    css.rel = 'stylesheet'; css.href = 'vendor/xterm/xterm.css';
    document.head.appendChild(css);
    const js = src => new Promise((ok, fail) => { const s = document.createElement('script'); s.src = src; s.onload = ok; s.onerror = () => fail(new Error(`Couldn't load ${src}`)); document.head.appendChild(s); });
    P.loading = js('vendor/xterm/xterm.js').then(() => js('vendor/xterm/addon-fit.js'));
    return P.loading;
  }
  function ptyShow(id) {
    P.on = id || '';
    $('term').classList.toggle('pty-on', !!P.on);
    for (const b of $('termTabs').querySelectorAll('.term-tab')) {
      const on = (b.dataset.tab || '') === P.on;
      b.classList.toggle('on', on); b.setAttribute('aria-selected', String(on));
    }
    for (const [tid, tab] of P.tabs) tab.box.hidden = tid !== P.on;
    const tab = P.tabs.get(P.on);
    $('termClear').hidden = false;
    if (tab) { requestAnimationFrame(() => { ptyFit(tab); tab.term.focus(); }); }
    else $('termCmd').focus();
    renderAde();
  }
  function ptyFit(tab) {
    if (!tab || tab.box.hidden || !tab.box.clientWidth) return;
    try { tab.fit.fit(); } catch (_) { return; }
    if (tab.id && !tab.done && (tab.cols !== tab.term.cols || tab.rows !== tab.term.rows)) {
      tab.cols = tab.term.cols; tab.rows = tab.term.rows;
      api('termResize', tab.id, tab.cols, tab.rows).catch(() => {});
    }
  }
  async function ptyOpen(what, runId) {
    if (!(window.Ocadox && window.Ocadox.isDesktop) && location.hostname !== '127.0.0.1' && location.hostname !== 'localhost') { toast('Terminals only open on this computer.'); return; }
    toggleTerm(true);
    try { await loadXterm(); } catch (err) { toast(err.message); return; }
    const box = document.createElement('div');
    box.className = 'term-pty';
    $('termPtys').appendChild(box);
    $('term').classList.add('pty-on');
    const term = new (window.Terminal.Terminal || window.Terminal)({
      cursorBlink: true, fontFamily: getComputedStyle(document.documentElement).getPropertyValue('--code').trim() || 'monospace', fontSize: 13, scrollback: 5000, allowProposedApi: false,
      theme: { background: '#0a1130', foreground: '#ece6da', cursor: '#ff8a5c', selectionBackground: '#33407a' },
    });
    const fit = new (window.FitAddon.FitAddon || window.FitAddon)();
    term.loadAddon(fit);
    term.open(box);
    try { fit.fit(); } catch (_) {}
    let r;
    try { r = await api('termOpen', what, runId || '', term.cols, term.rows); }
    catch (err) { term.dispose(); box.remove(); if (!P.tabs.size) $('term').classList.remove('pty-on'); toast(err.message || String(err)); return; }
    const tab = { id: r.id, run: r.run || '', title: r.title, term, fit, box, cols: term.cols, rows: term.rows, done: false };
    P.tabs.set(r.id, tab);
    // Keys go out one batch at a time, so they can't arrive out of order.
    tab.queue = ''; tab.sending = false;
    const flush = async () => {
      if (tab.sending || !tab.queue || tab.done) return;
      tab.sending = true;
      while (tab.queue && !tab.done) {
        const d = tab.queue; tab.queue = '';
        try { await api('termWrite', tab.id, d); } catch (_) { break; }
      }
      tab.sending = false;
    };
    term.onData(d => { tab.queue += d; flush(); });
    const b = document.createElement('button');
    b.type = 'button'; b.className = 'term-tab'; b.setAttribute('role', 'tab'); b.dataset.tab = r.id; b.title = r.cwd || '';
    b.innerHTML = `<span>${esc(r.title)}</span><span class="term-x" role="button" aria-label="Close ${esc(r.title)}" data-close="${esc(r.id)}">×</span>`;
    $('termTabs').appendChild(b);
    if (tab.run) term.write(`\x1b[2mThis terminal is in the task's own copy. The commands its agents run show up here too.\x1b[0m\r\n`);
    for (const e of (P.early[r.id] || [])) ptyEvent(e);
    delete P.early[r.id];
    ptyShow(r.id);
  }
  function ptyClose(id) {
    const tab = P.tabs.get(id);
    if (!tab) return;
    if (!tab.done) api('termClose', id).catch(() => {});
    tab.term.dispose(); tab.box.remove();
    P.tabs.delete(id);
    const b = $('termTabs').querySelector(`[data-tab="${CSS.escape(id)}"]`);
    if (b) b.remove();
    if (P.on === id) ptyShow([...P.tabs.keys()].pop() || '');
    renderAde();
  }
  function ptyEvent(e) {
    const tab = P.tabs.get(e.id);
    if (!tab) { (P.early[e.id] = P.early[e.id] || []).push(e); return; }
    if (e.data) tab.term.write(e.data);
    if ('exit' in e) {
      tab.done = true;
      tab.term.write(`\r\n\x1b[2m[Closed${e.exit != null ? `, exit ${e.exit}` : ''}. Close the tab or open a new terminal.]\x1b[0m\r\n`);
      const b = $('termTabs').querySelector(`[data-tab="${CSS.escape(e.id)}"]`);
      if (b) b.classList.add('done');
      renderAde();
    }
  }
  // The agent's own commands, shown in that task's terminal tabs.
  function agentShellEvent(e) {
    for (const tab of P.tabs.values()) {
      if (tab.run !== e.runId || tab.done) continue;
      if (e.command != null) tab.term.write(`\r\n\x1b[38;5;209m▸ ${e.label || 'agent ran'}: ${e.command.replace(/\r?\n/g, '\r\n  ')}\x1b[0m\r\n`);
      if (e.output != null) tab.term.write(`\x1b[2m${e.output.replace(/\r?\n/g, '\r\n')}\x1b[0m\r\n` + (e.ok === false ? '\x1b[31m(failed)\x1b[0m\r\n' : e.ok ? '\x1b[32m(passed)\x1b[0m\r\n' : e.seconds != null ? `\x1b[2m(${e.seconds}s)\x1b[0m\r\n` : ''));
    }
  }
  window.addEventListener('resize', () => { setTopH(); ptyFit(P.tabs.get(P.on)); });

  // Terminal view: like other ADEs, `ocadox chat` fills the window with chats
  // and tasks down the side. The classic view is one click away and stays the
  // default until you switch.
  function setTopH() { const h = document.querySelector('.top'); if (h) document.documentElement.style.setProperty('--top-h', h.offsetHeight + 'px'); }
  function adeOn() { return document.body.classList.contains('ade'); }
  function setView(ade) {
    document.body.classList.toggle('ade', ade);
    $('adeSide').hidden = !ade;
    try { localStorage.setItem('ocadox.view', ade ? 'terminal' : 'classic'); } catch (_) {}
    setTopH();
    if (ade) {
      toggleTerm(true);
      renderAde();
      if (![...P.tabs.values()].some(t => !t.done)) ptyOpen('chat', '');
      else ptyShow(P.on || [...P.tabs.keys()].pop());
    } else {
      toggleTerm(false);
    }
  }
  function adeTasks() { return (S.state && S.state.runs || []).filter(r => !['merged', 'discarded'].includes(r.state) && !r.replay).slice(-30).reverse(); }
  function renderAde() {
    if (!adeOn()) return;
    const cur = P.tabs.get(P.on);
    const item = (key, title, sub, state, on) => `<li><button type="button" class="ade-item${on ? ' on' : ''}" data-ade="${esc(key)}" data-state="${esc(state || '')}"><span><span class="dot" aria-hidden="true"></span>${esc(title)}</span>${sub ? `<small>${esc(sub)}</small>` : ''}</button></li>`;
    const proj = [...P.tabs.values()].filter(t => !t.run);
    $('adeProject').innerHTML = proj.length
      ? proj.map(t => item('tab:' + t.id, t.title, t.done ? 'closed' : t.title.startsWith('ocadox chat') ? 'chat with your models' : 'terminal', t.done ? 'stopped' : 'running', cur === t)).join('')
      : item('new:chat', 'ocadox chat', 'start a chat in your project', '', false);
    const tasks = adeTasks();
    $('adeTasks').innerHTML = tasks.map(r => {
      const open = [...P.tabs.values()].find(t => t.run === r.id && !t.done);
      return item('run:' + r.id, r.task.split('\n')[0].slice(0, 48), RUN_TEXT[r.state] || r.state, r.state, !!open && cur === open);
    }).join('');
    $('adeHint').hidden = tasks.length > 0;
  }
  function adeClick(key) {
    const [kind, id] = [key.slice(0, key.indexOf(':')), key.slice(key.indexOf(':') + 1)];
    if (kind === 'tab') ptyShow(id);
    else if (kind === 'new') ptyOpen(id, '');
    else if (kind === 'run') {
      const open = [...P.tabs.values()].find(t => t.run === id && !t.done);
      if (open) ptyShow(open.id); else ptyOpen('shell', id);
    }
    renderAde();
  }

  function renderAttach() {
    const l = $('attachList');
    l.hidden = !S.attach.length;
    l.innerHTML = S.attach.map((a, i) => `<li><img src="${a.data}" alt="Attached image ${i + 1}"><button type="button" class="btn btn-quiet" data-unattach="${i}" aria-label="Remove image ${i + 1}">Remove</button></li>`).join('');
  }

  function readFile(file) {
    return new Promise((ok, fail) => { const r = new FileReader(); r.onload = () => ok(r.result); r.onerror = fail; r.readAsDataURL(file); });
  }

  function pgTable(s) {
    if (!s || !s.exercises) return '';
    const row = (name, v) => `<tr><td>${esc(name)}</td><td>${v.exercises}</td><td>${v.pass_rate_1.toFixed(1)}%</td><td><b>${v.pass_rate_2.toFixed(1)}%</b></td></tr>`;
    return `<table class="cmp"><thead><tr><th>Language</th><th>Exercises</th><th>First try</th><th>After 2 tries</th></tr></thead><tbody>
      ${Object.entries(s.languages).map(([l, v]) => row(l, v)).join('')}${row('Total', s)}</tbody></table>`;
  }

  async function loadBenchmark() {
    const st = await api('benchmarkStatus').catch(() => null);
    if (!st) return;
    $('pgLangs').innerHTML = '<legend>Languages</legend>' + st.languages.map(l => `<label title="${esc(l.why || '')}"><input type="checkbox" value="${l.language}" ${l.ok ? 'checked' : 'disabled'}>${esc(l.language)}${l.ok ? '' : ' (not installed)'}</label>`).join('');
    const models = (S.state && S.state.models || []).filter(m => m.enabled);
    $('pgModel').innerHTML = '<option value="">Your lineup (the brain picks)</option>' + models.map(m => `<option value="${esc(m.id)}">Only ${esc(m.id)}</option>`).join('');
    pgRunning(st.running);
    const latest = st.latest && st.latest.summary;
    if (latest) {
      $('pgResult').innerHTML = pgTable(latest) + `<p class="hint">${st.latest.complete ? 'A full run: compare "After 2 tries" with the published polyglot scores at aider.chat/docs/leaderboards.' : 'Part of the benchmark. Only all 225 exercises compare directly with the published scores.'}</p>`;
    } else if (st.done) {
      $('pgResult').innerHTML = `<p class="hint">${st.done} exercises done so far.</p>` + pgTable(st.so_far);
    }
  }

  function pgRunning(on) {
    $('pgStart').hidden = on;
    $('pgStop').hidden = !on;
  }

  function onBenchmark(e) {
    if (e.phase === 'download') { pgRunning(true); $('pgProgress').textContent = 'Getting the exercises ready…'; }
    if (e.phase === 'progress') {
      const r = e.result, o = r.outcomes || [];
      const how = o[0] ? 'passed' : o.includes(true) ? 'passed on the second try' : 'failed';
      $('pgProgress').textContent = `${e.index} of ${e.total}: ${r.key} ${how} (${r.seconds}s).`;
    }
    if (e.phase === 'done') {
      pgRunning(false);
      $('pgProgress').textContent = e.stopped ? 'Stopped. Run it again to carry on.' : 'Finished.';
      loadBenchmark();
    }
    if (e.phase === 'error') { pgRunning(false); $('pgProgress').textContent = e.error; }
  }

  function showArt(a) {
    if (!a) return;
    $('artApp').value = a.app || '';
    $('artStat').textContent = !a.app ? 'Not set.' : !a.found ? 'Ocadox can’t find index.php there.' : !a.browser ? 'Found. Painting also needs Chrome, Chromium or Edge.' : 'Ready: agents can paint and record process videos.';
  }

  // Work in a copy: a full copy of the project to change and test; bring the
  // changes back to the main repository when they work.
  async function loadCopy() {
    const c = await api('copyInfo').catch(() => null);
    const bar = $('copyBar');
    if (!c) { bar.innerHTML = ''; return; }
    const name = p => esc(String(p).split(/[\\/]/).filter(Boolean).pop());
    bar.innerHTML = c.role === 'copy'
      ? `<span>Working in a copy of <b>${name(c.main)}</b>. Your main repository isn’t touched until you bring the changes back.</span>
         <button class="btn" type="button" id="copyBack">Bring changes back</button><button class="btn btn-quiet" type="button" id="copyUpdate">Get main’s changes</button>`
      : c.role === 'main'
      ? `<span>This project has a copy: <b>${name(c.copy)}</b>.</span><button class="btn btn-quiet" type="button" id="copyOpen">Open the copy</button><button class="btn btn-quiet" type="button" id="copyBack">Bring its changes back</button>`
      : `<button class="btn btn-quiet" type="button" id="copyMake" title="Makes a full copy of this project next to it. Ocadox changes the copy while you run and test it; bring the changes back when you know they work.">Work in a copy</button>`;
    S.copy = c;
  }

  async function openFolder(path) {
    if (Ocadox.openFolder) { await Ocadox.openFolder(path).catch(e => toast(String(e.message || e))); return; }
    toast(`Open it: in a terminal, cd "${path}" and run ocadox serve (or ocadox chat).`);
  }

  // ---- project folder picker -----------------------------------------------------------------
  const folderRow = f => `<li><button type="button" data-folder="${esc(f.path)}"><span>${esc(f.name)}</span>${f.project ? '<span class="tag">project</span>' : ''}<span class="where">${esc(f.where || '')}</span></button></li>`;

  async function browseFolder(path) {
    const r = await tryApi('folderBrowse', path || '');
    if (!r) return;
    S.folder = r;
    $('folderPath').value = r.path;
    $('folderHere').textContent = r.dirs.length ? `Folders in ${r.path}` : `No folders in ${r.path}`;
    $('folderUp').disabled = !r.parent && !r.roots.length;
    $('folderHome').hidden = !r.home;
    $('folderDirs').innerHTML = r.dirs.map(folderRow).join('');
  }

  async function openFolderPicker() {
    if (!$('folderDialog').open) $('folderDialog').showModal();
    $('folderNote').textContent = Ocadox.openFolder
      ? 'Ocadox restarts in the folder you open, and opens it there again next time. Pick a folder to look inside it.'
      : 'In the browser, Ocadox can\'t switch folders itself: pick one and it shows the command to start Ocadox there.';
    const recent = await tryApi('recentFolders') || [];
    $('folderRecentPart').hidden = !recent.length;
    $('folderRecent').innerHTML = recent.map(f => folderRow({ ...f, where: f.path })).join('');
    await browseFolder(S.state && S.state.workspace);
    $('folderPath').focus();
  }

  async function openPickedFolder() {
    const path = $('folderPath').value.trim();
    const r = await tryApi('folderBrowse', path);
    if (!r) return;
    if (S.state && r.path === S.state.workspace) { $('folderDialog').close(); toast('That folder is already open.'); return; }
    const busy = ((S.state && S.state.runs) || []).filter(x => ['planning', 'running', 'checking', 'review', 'queued'].includes(x.state)).length;
    if (busy && Ocadox.openFolder && S.folderSure !== r.path) {
      S.folderSure = r.path;
      $('folderNote').textContent = `${busy === 1 ? 'A task is' : busy + ' tasks are'} still working in this folder, and opening another stops ${busy === 1 ? 'it' : 'them'}. Press Open this folder again to go anyway.`;
      return;
    }
    $('folderDialog').close();
    await openFolder(r.path);
  }

  async function loadKeep() {
    const p = await api('keepPlan').catch(() => null);
    if (!p) return;
    $('keepNow').textContent = p.now.length ? `Kept loaded now: ${p.now.join(', ')}.` : 'No models are kept loaded now.';
    $('keepPlan').innerHTML = p.keep.map(m => `<li><b>${esc(m.id)}</b><span class="hint"> ${m.gb} GB</span></li>`).join('')
      + `<li class="hint">The best set that fits together: ${p.gb} of ${p.budget} GB.</li>`;
    $('keepOn').disabled = !p.keep.length;
    $('keepOff').hidden = !p.now.length;
  }

  async function loadMedia() {
    showArt(await api('artStatus').catch(() => null));
    showAudio(await api('audioStatus').catch(() => null));
    loadKeep();
    const st = await api('mediaStatus').catch(() => null);
    if (!st) return;
    $('mediaList').innerHTML = st.presets.map(p => `<li><b>${esc(p.label.split(':')[0])}</b> ${esc(p.label.split(':').slice(1).join(':').trim())}<span class="hint"> ${p.installed ? 'Ready' : `${p.to_download_gb} GB to download`}</span>${p.installed ? '' : ` <button class="btn" data-media-setup="${esc(p.id)}">Set up</button>`}</li>`).join('')
      + (st.ffmpeg ? '' : '<li class="hint">Watching videos also needs ffmpeg (Windows: <code>winget install Gyan.FFmpeg</code>).</li>');
    $('mediaImageQ').value = st.image_quality;
    $('mediaVideoQ').value = st.video_quality;
  }

  function showAudio(st) {
    if (!st) return;
    const rows = [
      ['voice', 'Voices', 'Speak lines in a described or copied voice. About 5 GB to download.', st.voice],
      ['music', 'Music and songs', 'Instrumentals and songs with sung lyrics, up to 10 minutes. About 10 GB to download; needs git.', st.music],
      ['', 'Sound effects', 'Coins, jumps, lasers, explosions and more, made instantly with no AI.', true],
    ];
    $('audioList').innerHTML = rows.map(([id, name, what, ready]) => `<li><b>${name}</b> ${what}<span class="hint"> ${ready ? 'Ready' : 'Not set up'}</span>${ready || !id ? '' : ` <button class="btn" data-audio-setup="${id}">Set up</button>`}</li>`).join('')
      + (st.mix ? '' : '<li class="hint">Putting sound on videos needs ffmpeg (Windows: <code>winget install Gyan.FFmpeg</code>).</li>');
  }

  function onMedia(e) {
    if (e.state === 'download') {
      const gb = n => (n / 1e9).toFixed(1);
      $('mediaProgress').textContent = `Downloading ${e.file}: ${gb(e.done)}${e.total ? ' of ' + gb(e.total) : ''} GB`;
    } else if (e.state === 'setup') {
      $('mediaProgress').textContent = e.text || '';
    } else if (e.state === 'ready') {
      $('mediaProgress').textContent = '';
      toast('Ready. Agents can use it during tasks now.');
      loadMedia();
    } else if (e.state === 'error') {
      $('mediaProgress').textContent = '';
      toast(e.error);
      loadMedia();
    } else if (e.state === 'making' && e.runId === S.runId) {
      activity('a-note', `<b>Making ${({ image: 'an image', video: 'a video', voice: 'a voice line', music: 'music', promo: 'a promo' })[e.kind] || 'it'}</b> ${esc(e.prompt)}`);
    } else if (e.state === 'working' && e.runId === S.runId) {
      activity('a-note', `<b>Still making ${({ image: 'the image', video: 'the video' })[e.kind] || 'it'}</b> ${e.minutes} minutes so far${e.kind === 'video' ? '. On a K80 a short video can take an hour or more.' : '.'}`);
    } else if (e.state === 'made' && e.runId === S.runId) {
      activity('a-pass', `<b>Made</b> ${esc(String(e.path).split(/[\\/]/).pop())} in ${e.seconds}s`);
    }
  }

  async function loadSkills() {
    const list = await api('skills').catch(() => []);
    $('skillList').innerHTML = list.map(k => `<li><b>${esc(k.name)}</b> ${esc(k.description)}<span class="hint"> ${esc(k.source)}${k.files.length ? `, ${k.files.length} more file${k.files.length === 1 ? '' : 's'}` : ''}</span></li>`).join('');
  }

  async function loadAgents() {
    const list = await api('agents').catch(() => []);
    S.agents = list;
    const how = { primary: 'its own tasks', subagent: 'a helper', all: 'tasks and helper' };
    $('agentList').innerHTML = list.map(a => `<li><b>@${esc(a.name)}</b> ${esc(a.description || '')}<span class="hint"> ${esc(how[a.mode] || '')}, runs on ${esc(a.runs_on || 'no model')}${a.source === 'built in' ? ', built in' : ''}</span></li>`).join('');
    const prim = list.filter(a => a.mode !== 'subagent');
    const sel = $('agentPick'), cur = sel.value;
    sel.innerHTML = '<option value="">Default agent</option>' + prim.map(a => `<option value="${esc(a.name)}">@${esc(a.name)}</option>`).join('');
    sel.value = prim.some(a => a.name === cur) ? cur : '';
    $('agentWrap').hidden = !prim.length || S.pmode !== 'build';
  }

  async function loadWorkers() {
    const r = await api('workers').catch(() => null);
    if (!r) return;
    $('wTemplate').innerHTML = r.templates.map(t => `<option value="${esc(t.name)}">${esc(t.name)}: ${esc(t.role)}</option>`).join('');
    $('workerList').innerHTML = r.workers.map(w => `<li data-worker="${esc(w.name)}"><b>@${esc(w.name)}</b> ${esc(w.role)}<span class="hint"> ${w.memory} note${w.memory === 1 ? '' : 's'}${w.routines.length ? `, ${w.routines.map(x => `${x.days.length ? x.days.join(',') + ' ' : 'daily '}${x.at}`).join('; ')}` : ''}${w.recent[0] ? `. Last job: ${esc(w.recent[0].task.slice(0, 60))} (${esc(w.recent[0].state)})` : ''}</span>
      <div class="worker-actions">
        <button class="btn" data-w="ask" type="button">Give a job</button>
        <button class="btn" data-w="teach" type="button">Teach</button>
        <button class="btn" data-w="memory" type="button">Memory</button>
        <button class="btn" data-w="routine" type="button">Add routine</button>
        <button class="btn" data-w="desk" type="button">Desk</button>
        <button class="btn" data-w="remove" type="button">Let go</button>
      </div><div class="hint" data-w-out></div></li>`).join('') || '<li class="hint">No workers yet. Hire one below.</li>';
  }

  async function loadConnections() {
    const r = await api('connections').catch(() => null);
    if (!r) return;
    $('connList').innerHTML = r.presets.map(p => `<li data-conn="${esc(p.id)}"><b>${esc(p.name)}</b> ${esc(p.what)}
      <span class="hint">${p.added ? ` Connected${p.tools != null ? `, ${p.tools} tools` : ''}.` : p.ready ? '' : ` ${esc(p.fix)}`}</span>
      <div class="hint">${esc(p.note)}</div>
      ${p.added ? '<button class="btn" type="button" data-conn-remove>Disconnect</button>'
        : p.ready ? `<form class="media-q" data-conn-form>${p.secrets.map(s => `<label>${esc(s.label)} <input name="${esc(s.key)}" size="24" ${s.key === 'FOLDERS' ? '' : 'type="password"'} autocomplete="off" spellcheck="false" required placeholder="${esc(s.where)}"></label>`).join('')}<button class="btn">Connect</button></form>` : ''}</li>`).join('')
      + r.others.map(o => `<li data-conn="${esc(o.name)}"><b>${esc(o.name)}</b><span class="hint"> ${o.hosted ? 'Hosted' : 'MCP server'}${o.tools != null ? `, ${o.tools} tools` : ', not running'}.</span> ${o.hosted ? '<button class="btn" type="button" data-conn-login>Sign in again</button> ' : ''}<button class="btn" type="button" data-conn-remove>Disconnect</button></li>`).join('');
  }

  async function loadMessages() {
    const st = await api('messagesStatus').catch(() => null);
    if (!st) return;
    $('msgPair').disabled = !st.telegram;
    $('msgStat').textContent = !st.telegram ? 'No bot set up yet.' : st.offline ? 'Offline mode is on, so messages are paused.' : `Bot set up. ${st.paired} chat${st.paired === 1 ? '' : 's'} paired.`;
  }

  async function loadCompare() {
    const c = await api('compareLatest');
    $('cmpSection').hidden = !c;
    if (!c) return;
    const r = c.report;
    $('cmpWhen').textContent = `${r.tasks.length} tasks on ${r.gpu || 'this machine'}, ${new Date(r.at * 1000).toLocaleString()}. Each agent ran alone in a fresh folder; tests it never saw decided.`;
    const cell = (a, t) => { const x = r.results.find(x => x.agent === a && x.task === t); return x ? `<td class="${x.pass ? 'ok' : 'bad'}">${x.pass ? 'Pass' : 'Fail'} <span class="hint">${x.seconds}s</span></td>` : '<td></td>'; };
    $('cmpTable').innerHTML = `<table class="cmp"><thead><tr><th>Task</th>${r.agents.map(a => `<th>${esc(a)}</th>`).join('')}</tr></thead><tbody>
      ${r.tasks.map(t => `<tr><td>${esc(t)}</td>${r.agents.map(a => cell(a, t)).join('')}</tr>`).join('')}
      <tr><th>Total</th>${r.agents.map(a => `<th>${r.totals[a].passed} of ${r.totals[a].of}</th>`).join('')}</tr></tbody></table>`;
  }

  async function loadNight() {
    const n = await api('nightStatus');
    $('nEnabled').checked = !!n.config.enabled;
    $('nStart').value = n.config.start;
    $('nEnd').value = n.config.end;
    $('nTrainable').textContent = n.trainable.length
      ? `Models it will train: ${n.trainable.join(', ')}. Needs ${n.config.min_examples} verified examples per model first.`
      : 'No model has a "train" section yet. Add "train": {"hf_base": "<Hugging Face id>"} to a model in ocadox.config.json.';
    $('nightBtn').disabled = !!n.job;
    const last = (n.history || []).slice(-3).reverse();
    $('nightHistory').innerHTML = last.map(h => (h.reports || []).map(r => `<p class="night-report"><b>${esc(r.model)}</b> (${esc(r.skill)}): ${
      r.result === 'promoted' ? `promoted ${esc(r.candidate)}, ${r.new_score.toFixed(1)} vs ${r.old_score.toFixed(1)} on your tasks`
      : r.result === 'kept' ? `kept the current model; the new adapter scored ${r.new_score.toFixed(1)} vs ${r.old_score.toFixed(1)}`
      : esc(r.why || r.result)}</p>`).join('')).join('');
  }

  function onNight(e) {
    const log = $('nightLog');
    if (e.state === 'running') { log.textContent = ''; log.hidden = false; $('nightBtn').disabled = true; }
    if (e.state === 'progress' && e.text) { log.hidden = false; log.textContent += e.text + '\n'; log.scrollTop = log.scrollHeight; }
    if (e.state === 'done' || e.state === 'failed') {
      $('nightBtn').disabled = false;
      if (e.error) log.textContent += e.error + '\n';
      if (!$('improve').hidden) loadNight();
      refreshSoon();
    }
  }

  // ---- wiring -------------------------------------------------------------------
  function wire() {
    $('promptForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      const task = $('task').value.trim();
      if (S.run && ACTIVE.includes(S.run.state)) {
        if (!task) { toast('Write a message for the run first.'); $('task').focus(); return; }
        const ok = await tryApi('say', S.runId, task);
        if (ok) $('task').value = '';
        return;
      }
      if (!task) { toast(S.pmode === 'ask' ? 'Write your question first.' : 'Describe what you want built first.'); $('task').focus(); return; }
      const prevId = S.runId;
      S.runId = null;
      const gi = /^\/issue\s+#?(\S+)/i.exec(task), gp = /^\/pr\s+#?(\d+)/i.exec(task);
      const r = gi ? await tryApi('fromIssue', gi[1], { review: $('reviewPlan').checked })
        : gp ? await tryApi('reviewPr', gp[1])
        : S.pmode === 'follow'
        ? await tryApi('followUp', prevId, task)
        : await tryApi('startRun', task, { mode: S.pmode === 'ask' ? 'ask' : 'build', style: S.pmode === 'plan' ? 'steps' : 'agent', agent: S.pmode === 'build' ? $('agentPick').value : '', attempts: S.pmode === 'build' && +$('attemptsPick').value ? +$('attemptsPick').value : undefined, scope: $('scopePick').value.trim() || undefined, quiet: $('quietPick').checked, review: S.pmode === 'plan' && $('reviewPlan').checked, images: S.attach });
      if (!r) { S.runId = prevId; return; }
      S.runId = r.runId; S.steps = new Map(); S.routes = {}; S.looks = {}; S.tourneys = {};
      S.run = { id: r.runId, task: r.task || task, state: 'planning', steps: [], mode: gp || S.pmode === 'ask' ? 'ask' : 'build', source: gi ? 'issue' : gp ? `pr #${gp[1]}` : undefined, quiet: $('quietPick').checked };
      S.pmode = S.pmode === 'follow' ? 'build' : S.pmode;
      $('activity').innerHTML = '';
      $('task').value = '';
      S.attach = []; renderAttach();
      showScan();
      renderRun();
    });
    $('stopBtn').addEventListener('click', () => api('stopRun', S.runId));
    $('termBtn').addEventListener('click', () => toggleTerm());
    $('termClose').addEventListener('click', () => toggleTerm(false));
    $('termClear').addEventListener('click', () => { const tab = P.tabs.get(P.on); if (tab) tab.term.clear(); else $('termOut').textContent = ''; });
    $('termNewShell').addEventListener('click', () => ptyOpen('shell', $('termWhere').value));
    $('viewBtn').addEventListener('click', () => setView(true));
    $('adeClassic').addEventListener('click', () => setView(false));
    $('adeChat').addEventListener('click', () => ptyOpen('chat', ''));
    $('adeShell').addEventListener('click', () => ptyOpen('shell', ''));
    $('adeSide').addEventListener('click', ev => { const b = ev.target.closest('[data-ade]'); if (b) adeClick(b.dataset.ade); });
    try { if (localStorage.getItem('ocadox.view') === 'terminal') setTimeout(() => setView(true), 0); } catch (_) {}
    $('termNewChat').addEventListener('click', () => ptyOpen('chat', $('termWhere').value));
    $('runTermBtn').addEventListener('click', () => { if (S.runId) ptyOpen('shell', S.runId); });
    $('termTabs').addEventListener('click', ev => {
      const x = ev.target.closest('[data-close]');
      if (x) { ev.stopPropagation(); ptyClose(x.dataset.close); return; }
      const b = ev.target.closest('.term-tab');
      if (b) ptyShow(b.dataset.tab || '');
    });
    document.addEventListener('keydown', ev => {
      if (ev.ctrlKey && ev.shiftKey && (ev.key === '~' || ev.code === 'Backquote')) { ev.preventDefault(); ptyOpen('shell', $('termWhere').value); return; }
      if (ev.ctrlKey && ev.key === '`') { ev.preventDefault(); if (adeOn()) setView(false); else toggleTerm(); }
    }, true);
    $('termForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      const v = $('termCmd').value;
      $('termCmd').value = '';
      if (T.id) { termWrite(v + '\n', 'term-cmd'); await tryApi('termInput', T.id, v); return; }
      if (!v.trim()) return;
      if (v.trim() === 'clear' || v.trim() === 'cls') { $('termOut').textContent = ''; return; }
      T.history.push(v); T.at = T.history.length;
      const r = await tryApi('termStart', v, $('termWhere').value);
      if (!r) return;
      T.id = r.id;
      $('termStatus').textContent = 'Running… Ctrl+C stops it';
      $('termPrompt').textContent = '›';
      $('termCmd').placeholder = 'Type input for the command, or Ctrl+C to stop it';
      if (T.early[r.id]) { const done = T.early[r.id]; delete T.early[r.id]; termEvent(done); }
    });
    $('termCmd').addEventListener('keydown', ev => {
      if (ev.ctrlKey && ev.key === 'c' && T.id && !window.getSelection().toString()) { ev.preventDefault(); api('termStop', T.id); return; }
      if (T.id || !T.history.length) return;
      if (ev.key === 'ArrowUp') { ev.preventDefault(); T.at = Math.max(0, T.at - 1); $('termCmd').value = T.history[T.at]; }
      if (ev.key === 'ArrowDown') { ev.preventDefault(); T.at = Math.min(T.history.length, T.at + 1); $('termCmd').value = T.history[T.at] || ''; }
    });
    // Screenshots and mockups: paste or drop into the task box (up to 4).
    S.attach = [];
    const addImages = async files => {
      for (const f of files) {
        if (!f.type.startsWith('image/')) continue;
        if (S.attach.length >= 4) { toast('Up to 4 images per task.'); break; }
        if (f.size > 8e6) { toast(`${f.name || 'That image'} is over 8 MB.`); continue; }
        S.attach.push({ name: f.name || `pasted-${S.attach.length + 1}.png`, data: await readFile(f) });
      }
      renderAttach();
    };
    $('task').addEventListener('paste', ev => {
      const files = [...(ev.clipboardData ? ev.clipboardData.files : [])];
      if (files.some(f => f.type.startsWith('image/'))) { ev.preventDefault(); addImages(files); }
    });
    $('task').addEventListener('dragover', ev => { ev.preventDefault(); $('task').classList.add('drop'); });
    $('task').addEventListener('dragleave', () => $('task').classList.remove('drop'));
    $('task').addEventListener('drop', ev => { ev.preventDefault(); $('task').classList.remove('drop'); addImages([...ev.dataTransfer.files]); });
    $('attachList').addEventListener('click', ev => {
      const b = ev.target.closest('[data-unattach]');
      if (b) { S.attach.splice(+b.dataset.unattach, 1); renderAttach(); }
    });
    $('prBtn').addEventListener('click', async () => {
      $('prBtn').disabled = true;
      toast('Pushing a branch and opening the pull request…');
      const r = await tryApi('openPr', S.runId);
      $('prBtn').disabled = false;
      if (r && S.run) { S.run.prUrl = r.url; renderRun(); toast('Pull request opened.'); }
    });
    $('postReviewBtn').addEventListener('click', async () => {
      const r = await tryApi('postReview', S.runId);
      if (r && S.run) { S.run.posted = true; renderRun(); toast(`Posted the review on pull request #${r.pr}.`); }
    });
    document.querySelectorAll('[data-pmode]').forEach(b => b.addEventListener('click', () => { S.pmode = b.dataset.pmode; renderComposer(); $('task').focus(); }));
    $('prAdd').addEventListener('click', () => { $('prSteps').insertAdjacentHTML('beforeend', planRow()); $('prSteps').lastElementChild.querySelector('textarea').focus(); });
    $('prSteps').addEventListener('click', ev => { const b = ev.target.closest('[data-pr-remove]'); if (b) b.closest('li').remove(); });
    $('prStart').addEventListener('click', async () => {
      const steps = editedPlan();
      if (!steps.length) { toast('Keep at least one step, or stop the run.'); return; }
      await tryApi('approvePlan', S.runId, steps);
      $('planReview').hidden = true;
    });
    $('prReplan').addEventListener('click', async () => {
      const notes = $('prNotes').value.trim();
      if (!notes) { toast('Write what the planner should change first.'); $('prNotes').focus(); return; }
      await tryApi('replan', S.runId, notes);
      $('planReview').hidden = true;
    });
    $('teachForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      const t = $('teachText').value.trim();
      if (!t) return;
      const r = await tryApi('addLesson', t);
      if (r) { $('teachText').value = ''; toast('Remembered. Every step in this project will follow it.'); if (!$('improve').hidden) renderLessons(r.lessons); }
    });
    $('task').addEventListener('input', renderCmdList);
    $('task').addEventListener('keydown', ev => {
      if ($('cmdList').hidden) return;
      if (ev.key === 'Tab' || (ev.key === 'Enter' && !ev.ctrlKey && !ev.metaKey)) {
        const first = $('cmdList').querySelector('[data-cmd]');
        if (first) { ev.preventDefault(); useCmd(first.dataset.cmd); }
      }
      if (ev.key === 'Escape') $('cmdList').hidden = true;
    });
    $('cmdList').addEventListener('click', ev => { const li = ev.target.closest('[data-cmd]'); if (li) useCmd(li.dataset.cmd); });
    $('runTabs').addEventListener('click', ev => { const b = ev.target.closest('[data-run]'); if (b) showRun(b.dataset.run); });
    $('schedForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      const s = { name: $('sName').value.trim(), task: $('sTask').value.trim(), at: $('sAt').value, days: [...document.querySelectorAll('#sDays input:checked')].map(x => x.value), enabled: true };
      if (await saveSchedules([...S.schedules, s])) { $('schedForm').reset(); $('sAt').value = '03:00'; toast(`Scheduled. It runs at ${s.at}${s.days.length ? ' on ' + s.days.join(', ') : ' every day'}.`); }
    });
    $('schedList').addEventListener('click', async ev => {
      const del = ev.target.closest('[data-sched-del]'), go = ev.target.closest('[data-sched-run]');
      if (del) await saveSchedules(S.schedules.filter((_, i) => i !== +del.dataset.schedDel));
      if (go) { const r = await tryApi('runSchedule', S.schedules[+go.dataset.schedRun].name); if (r) toast('Started. It runs unattended; check it in the run list.'); }
    });
    $('schedList').addEventListener('change', async ev => {
      const on = ev.target.closest('[data-sched-on]');
      if (on) await saveSchedules(S.schedules.map((s, i) => i === +on.dataset.schedOn ? { ...s, enabled: on.checked } : s));
    });
    $('parRuns').addEventListener('input', () => { $('oPar').textContent = $('parRuns').value; });
    $('parRuns').addEventListener('change', () => tryApi('setParallel', +$('parRuns').value).then(refreshSoon));
    $('doctorBtn').addEventListener('click', () => tryApi('doctor', []));
    const packParts = () => Object.fromEntries([...document.querySelectorAll('#packParts input')].map(i => [i.value, i.checked]));
    $('pgStart').addEventListener('click', async () => {
      const languages = [...document.querySelectorAll('#pgLangs input:checked')].map(i => i.value);
      if (!languages.length) { toast('Pick at least one language you have installed.'); return; }
      const limit = $('pgLimit').value ? +$('pgLimit').value : null;
      const r = await tryApi('benchmarkStart', { languages, limit, model: $('pgModel').value, attempts: +$('pgAttempts').value, fresh: $('pgFresh').checked });
      if (r) { pgRunning(true); $('pgFresh').checked = false; }
    });
    $('pgStop').addEventListener('click', async () => {
      await tryApi('benchmarkStop');
      $('pgProgress').textContent = 'Stopping after the exercise that is running…';
    });
    $('skillForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      const r = await tryApi('saveSkill', $('skName').value, $('skDesc').value, $('skBody').value, $('skEverywhere').checked);
      if (r) { toast('Saved. Agents will load it when a task matches.'); $('skillForm').reset(); loadSkills(); }
    });
    $('agentForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      const off = [...document.querySelectorAll('.agOff:checked')].map(i => i.value);
      const r = await tryApi('saveAgent', $('agName').value, $('agDesc').value, $('agMode').value, $('agModel').value, off, $('agPrompt').value);
      if (r) { toast(`Saved. Start a task with @${$('agName').value.trim().toLowerCase()}.`); $('agentForm').reset(); loadAgents(); }
    });
    $('packForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      const r = await tryApi('packExport', $('packName').value, $('packDesc').value, packParts());
      if (r) $('packOut').textContent = `Saved ${r.path} (${(r.bytes / 1e6).toFixed(1)} MB).`;
    });
    $('packFile').addEventListener('change', async ev => {
      const f = ev.target.files[0];
      ev.target.value = '';
      if (!f) return;
      if (f.size > 200e6) { toast('That pack is too big to upload here. Use ocadox pack import <file> in a terminal.'); return; }
      const up = await tryApi('packUpload', f.name, await readFile(f));
      if (!up) return;
      const p = await tryApi('packPreview', up.path);
      if (!p) return;
      const c = p.contents || {};
      $('packPreview').innerHTML = `<div class="pack-card"><p><b>${esc(p.name)}</b></p><p class="hint">${esc(p.description || '')}</p>
        <p class="hint">${[c.models && `${c.models} models`, c.scores && `${c.scores} scored models`, c.lessons && `${c.lessons} lessons`, c.commands && `${c.commands} commands`, c.design && 'a design brief', c.adapters && `${c.adapters} trained adapters`].filter(Boolean).join(', ') || 'Nothing inside.'}</p>
        <button class="btn btn-hot" type="button" id="packGo">Import</button></div>`;
      $('packGo').addEventListener('click', async () => {
        const r = await tryApi('packImport', up.path, packParts());
        if (!r) return;
        const bits = [r.models_added && r.models_added.length && `${r.models_added.length} models`, r.scores_added && `${r.scores_added} scores`, r.lessons_added && `${r.lessons_added} lessons`, r.commands_added && r.commands_added.length && `${r.commands_added.length} commands`, r.design === 'added' && 'the design brief', r.adapters_added && r.adapters_added.length && `${r.adapters_added.length} adapters`].filter(Boolean);
        $('packPreview').innerHTML = `<p class="hint">Added ${bits.join(', ') || 'nothing new: you already had all of it'}.${(r.models_skipped || []).length ? ' Skipped: ' + esc(r.models_skipped.join(', ')) + '.' : ''}${(r.adapter_notes || []).length ? ' ' + esc(r.adapter_notes.join(' ')) : ''}</p>`;
        refresh();
      });
    });
    $('machineForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      toast('Contacting the machine…');
      const r = await tryApi('addMachine', $('mAddr').value.trim(), $('mTok').value.trim());
      if (!r) return;
      $('machineForm').reset();
      toast(r.models.length ? `Added ${r.name} with ${r.models.length} model${r.models.length === 1 ? '' : 's'}.` : `Added ${r.name}. It has none of the preset models yet: pull some there with ollama pull.`);
      tryApi('machines').then(renderMachines);
      refresh();
    });
    $('machineList').addEventListener('click', async ev => {
      const b = ev.target.closest('[data-rm-machine]');
      if (b) renderMachines(await tryApi('removeMachine', b.dataset.rmMachine));
    });
    $('vpsForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      let host = $('vpsHost').value.trim();
      const port = +$('vpsPort').value;
      if (port && !/(:\d+$|-p\s*\d+)/.test(host)) host = `ssh -p ${port} ${host}`;
      const pass = $('vpsPass').value;
      $('vpsPass').value = '';
      const r = await vpsAction(() => vpsApi('vpsConnect', host, pass, $('vpsName').value.trim()), pass ? 'Logging in with the password and adding Ocadox\'s key…' : 'Connecting…');
      if (!r) return;
      await loadVps();
      $('vpsNote').textContent = r.message || '';
      if (r.need === 'password') {
        $('vpsKeyText').textContent = r.line;
        $('vpsKey').hidden = false;
        $('vpsPass').focus();
        return;
      }
      $('vpsKey').hidden = true;
      if (r.ok) {
        $('vpsForm').reset();
        toast(r.message);
        // Straight on to choosing what runs there.
        V.setupFor = r.vps.id; $('vpsDialogName').textContent = r.vps.id;
        $('vsRepoField').hidden = !$('vsServer').checked;
        $('vpsDialog').showModal();
      }
    });
    $('vpsKeyCopy').addEventListener('click', async () => {
      try { await navigator.clipboard.writeText($('vpsKeyText').textContent); toast('Copied Ocadox\'s SSH key.'); } catch (_) { toast('Select the key and copy it.'); }
    });
    $('vsServer').addEventListener('change', () => { $('vsRepoField').hidden = !$('vsServer').checked; });
    $('vpsDialog').addEventListener('close', async () => {
      if ($('vpsDialog').returnValue !== 'go' || !V.setupFor) return;
      const servers = [['vsOllama', 'ollama'], ['vsLlama', 'llamacpp'], ['vsVllm', 'vllm']].filter(([id]) => $(id).checked).map(([, n]) => n).join(' ');
      if (!servers) { toast('Choose at least one model server.'); return; }
      const opts = {
        server: $('vsServer').checked, repo: $('vsRepo').value.trim(), servers,
        llamacpp_models: $('vsGguf').value.trim(), vllm_model: $('vsVllmModel').value.trim(), data_dir: $('vsDataDir').value.trim(),
        images: $('vsImages').checked, ts_authkey: $('vsAuth').value.trim(),
      };
      if ($('vsModels').value.trim()) opts.models = $('vsModels').value.trim();
      $('vsAuth').value = '';
      V.logs[V.setupFor] = [];
      if (await vpsApi('vpsSetup', V.setupFor, opts)) { toast(`Setting up ${V.setupFor}. It takes a while; the log shows each step.`); loadVps(); }
    });
    $('vpsList').addEventListener('submit', async ev => {
      const f = ev.target.closest('[data-vps-pull-model]');
      if (!f) return;
      ev.preventDefault();
      const id = f.dataset.vpsPullModel, name = f.querySelector('input').value.trim();
      toast(`Pulling ${name} on ${id}…`);
      const st = await vpsAction(() => vpsApi('vpsModel', id, 'pull', name), `Pulling ${name}…`);
      if (st) { V.status[id] = st; renderVps(); toast(`Pulled ${name}.`); tryApi('machines').then(renderMachines); }
    });
    $('vpsList').addEventListener('click', async ev => {
      const b = ev.target.closest('button');
      if (!b) return;
      const d = b.dataset;
      if (d.vpsSetup) {
        V.setupFor = d.vpsSetup; $('vpsDialogName').textContent = d.vpsSetup;
        $('vsRepoField').hidden = !$('vsServer').checked;
        $('vpsDialog').showModal();
      } else if (d.vpsStatus) {
        const st = await vpsAction(() => vpsApi('vpsStatus', d.vpsStatus), 'Asking the server…');
        if (st) { V.status[d.vpsStatus] = st; renderVps(); }
      } else if (d.vpsRestart) {
        const r = await vpsAction(() => vpsApi('vpsService', d.vpsRestart, 'restart', d.svc), `Restarting ${d.svc}…`);
        if (r) toast(r.message);
      } else if (d.vpsLogs) {
        const r = await vpsAction(() => vpsApi('vpsLogs', d.vpsLogs, d.svc), 'Reading the log…');
        if (r) { V.logs[d.vpsLogs] = [`— ${d.svc}'s log —`, ...r.log.split('\n')]; renderVps(); }
      } else if (d.vpsRmModel) {
        if (b.dataset.armed !== '1') { b.dataset.armed = '1'; b.textContent = 'Remove it?'; return; }
        const st = await vpsAction(() => vpsApi('vpsModel', d.vpsRmModel, 'remove', d.model), 'Removing…');
        if (st) { V.status[d.vpsRmModel] = st; renderVps(); tryApi('machines').then(renderMachines); }
      } else if (d.vpsPush) {
        const r = await vpsAction(() => vpsApi('vpsPush', d.vpsPush), 'Pushing this project and the brain…');
        if (r) toast(r.message);
      } else if (d.vpsPull) {
        const r = await vpsAction(() => vpsApi('vpsPull', d.vpsPull), 'Pulling from the server…');
        if (r) { toast(r.message); refreshSoon(); }
      } else if (d.vpsUpdate) {
        const r = await vpsAction(() => vpsApi('vpsService', d.vpsUpdate, 'update', ''), 'Updating Ocadox there…');
        if (r) toast(r.message);
      } else if (d.vpsReboot) {
        if (b.dataset.armed !== '1') { b.dataset.armed = '1'; b.textContent = 'Reboot it?'; return; }
        const r = await vpsApi('vpsService', d.vpsReboot, 'reboot', '');
        if (r) toast(r.message);
      } else if (d.vpsRemove) {
        if (b.dataset.armed !== '1') { b.dataset.armed = '1'; b.textContent = 'Remove it from Ocadox?'; return; }
        if (await vpsApi('vpsRemove', d.vpsRemove)) { delete V.status[d.vpsRemove]; loadVps(); toast('Removed it from the list. The server itself is unchanged.'); }
      }
    });
    $('machineList').addEventListener('change', async ev => {
      const t = ev.target;
      if (t.matches('[data-runs-on]')) {
        const r = await tryApi('setModelsRunOn', t.value);
        if (!r) { tryApi('machines').then(renderMachines); return; }
        renderMachines(r);
        toast({ elsewhere: "Your models now run on your VPS or rented GPUs. This computer's GPU is free.", here: 'Your models now run only on this computer.', both: 'Your models run on every machine.' }[t.value]);
        refreshSoon();
      } else if (t.matches('[data-speed]')) {
        const r = await tryApi('setMachineSpeed', t.dataset.speed, +t.value);
        if (r) renderMachines(r);
      }
    });
    $('phoneBtn').addEventListener('click', async () => renderPhone(await tryApi('phone', $('phoneOut').hidden)));
    $('offlineOn').addEventListener('change', async () => { const r = await tryApi('setOffline', $('offlineOn').checked); if (r) { renderNet(r); toast(r.offline ? 'Offline mode is on.' : 'Offline mode is off.'); refreshSoon(); } });
    $('setupBtn').addEventListener('click', () => { openImprove(false); openSetup(); });
    $('setupClose').addEventListener('click', () => $('setup').close());
    $('setupRescan').addEventListener('click', openSetup);
    $('setupModels').addEventListener('change', setupTotal);
    $('setupGo').addEventListener('click', setupGo);
    $('setupTry').addEventListener('click', async () => {
      $('setup').close();
      const r = await tryApi('startRun', 'What does this project do, and how is it organized?', { mode: 'ask' });
      if (r) { S.runId = r.runId; S.steps = new Map(); S.run = { id: r.runId, task: 'What does this project do, and how is it organized?', state: 'planning', mode: 'ask', steps: [] }; renderRun(); }
    });
    $('tuneBtn').addEventListener('click', async () => {
      const r = await tryApi('tune');
      if (!r) return;
      $('tuneOut').innerHTML = r.files.length ? r.files.map((f, i) => `<div class="tune-file"><div class="imp-row"><b>${esc(f.name)}</b><button class="btn btn-quiet" type="button" data-copy="${i}">Copy</button></div><p class="hint">Saved to ${esc(f.path)}</p><pre>${esc(f.text)}</pre></div>`).join('')
        : '<p class="hint">No Ollama or llama.cpp models in your config, so there’s nothing to tune.</p>';
      S.tune = r.files;
    });
    $('tuneOut').addEventListener('click', async ev => {
      const b = ev.target.closest('[data-copy]');
      if (!b) return;
      try { await navigator.clipboard.writeText(S.tune[+b.dataset.copy].text); toast('Copied.'); } catch { toast('Couldn’t copy here. Select the text instead.'); }
    });
    $('findForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      const q = $('findText').value.trim();
      if (!q) return;
      $('findHits').innerHTML = '<li class="hint">Searching…</li>';
      const hits = await tryApi('findCode', q);
      if (!hits) { $('findHits').innerHTML = ''; return; }
      $('findHits').innerHTML = hits.length
        ? hits.map(h => `<li><b>${esc(h.path)}:${h.start}–${h.end}</b><pre>${esc(h.text.split('\n').slice(1, 7).join('\n'))}</pre></li>`).join('')
        : '<li class="hint">Nothing matched. Try other words.</li>';
    });
    $('lessonForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      const t = $('lessonText').value.trim();
      if (!t) return;
      const r = await tryApi('addLesson', t);
      if (r) { $('lessonText').value = ''; renderLessons(r.lessons); }
    });
    $('lessons').addEventListener('click', async ev => {
      const b = ev.target.closest('[data-lesson]');
      if (!b) return;
      const r = await tryApi('removeLesson', +b.dataset.lesson);
      if (r) renderLessons(r.lessons);
    });
    $('task').addEventListener('keydown', ev => {
      if (ev.key === 'Enter' && (ev.ctrlKey || ev.metaKey)) $('promptForm').requestSubmit();
    });
    $('pauseBtn').addEventListener('click', () => api('setGovernor', { paused: !S.state.governor.manual }).then(refresh));
    $('capAllow').addEventListener('click', () => allowPowerCap($('capAllow')));
    $('setupCapAllow').addEventListener('click', () => allowPowerCap($('setupCapAllow'), $('setupCapNote')));
    $('limitsBtn').addEventListener('click', () => { $('improve').hidden = true; openLimits($('limits').hidden); });
    $('improveBtn').addEventListener('click', () => openImprove($('improve').hidden));
    $('improveClose').addEventListener('click', () => openImprove(false));
    document.addEventListener('keydown', ev => { if (ev.key === 'Escape' && !$('improve').hidden) openImprove(false); });
    $('updateBtn').addEventListener('click', async () => {
      $('updateBtn').disabled = true;
      $('updateBtn').textContent = 'Downloading the update…';
      try { await Ocadox.installUpdate(); } catch (err) { toast(String(err.message || err)); $('updateBtn').disabled = false; $('updateBtn').textContent = 'Try the update again'; }
    });
    $('shareBtn').addEventListener('click', async () => {
      const r = await tryApi('benchShare');
      if (r) $('shareOut').textContent = `Saved ${r.csv} and ${r.json}.`;
    });
    $('sendBtn').addEventListener('click', async () => {
      const r = await tryApi('benchSend');
      if (r) $('shareOut').textContent = 'Sent to the shared board.';
    });
    $('benchBtn').addEventListener('click', () => api('benchMine', $('benchSkill').value, [], +$('benchTasks').value));
    const saveT = () => api('setTournament', { enabled: $('tEnabled').checked, only_fixes: $('tFixes').checked, size: +$('tSize').value }).then(refreshSoon);
    $('tEnabled').addEventListener('change', saveT);
    $('tFixes').addEventListener('change', saveT);
    $('tSize').addEventListener('input', () => { $('oTSize').textContent = $('tSize').value; });
    $('tSize').addEventListener('change', saveT);
    const saveTV = () => api('setTournament', { visual: $('tVisual').checked, pick: $('tPick').checked ? 'you' : 'auto' }).then(refreshSoon);
    $('tVisual').addEventListener('change', saveTV);
    $('tPick').addEventListener('change', saveTV);
    $('designSave').addEventListener('click', async () => { const d = await api('setDesign', $('designText').value); if (d) { renderDesign(d); toast('Design brief saved. UI steps follow it from the next step on.'); } });
    // Replacing a written brief takes a second click (no browser dialogs in the desktop app).
    $('designTemplate').addEventListener('click', () => {
      const b = $('designTemplate');
      if ($('designText').value.trim() && b.dataset.armed !== '1') {
        b.dataset.armed = '1';
        b.textContent = 'Replace your brief with the example?';
        setTimeout(() => { b.dataset.armed = ''; b.textContent = 'Start from an example'; }, 4000);
        return;
      }
      b.dataset.armed = ''; b.textContent = 'Start from an example';
      $('designText').value = S.design ? S.design.template : '';
      $('designText').focus();
    });
    $('designFile').addEventListener('change', async ev => {
      const f = ev.target.files[0];
      ev.target.value = '';
      if (!f) return;
      if (f.size > 6e6) { toast('That image is over 6 MB. Use a smaller screenshot.'); return; }
      const d = await api('addDesignImage', f.name, await readFile(f));
      if (d) renderDesign(d);
    });
    $('designImages').addEventListener('click', async ev => {
      const b = ev.target.closest('[data-remove-ref]');
      if (!b) return;
      const d = await api('removeDesignImage', b.dataset.removeRef);
      if (d) renderDesign(d);
    });
    document.addEventListener('click', ev => {
      const open = ev.target.closest('[data-pick-open]');
      if (open) { openPicker(open.dataset.pickOpen); return; }
      const pick = ev.target.closest('[data-pick]');
      if (pick) { api('pickEntrant', S.runId, pick.dataset.step, +pick.dataset.pick); $('picker').close(); toast(`Keeping page ${pick.dataset.pick}.`); }
    });
    $('pickerClose').addEventListener('click', () => $('picker').close());
    const saveN = () => api('setNight', { enabled: $('nEnabled').checked, start: $('nStart').value, end: $('nEnd').value });
    $('nEnabled').addEventListener('change', saveN);
    $('nStart').addEventListener('change', saveN);
    $('nEnd').addEventListener('change', saveN);
    $('nightBtn').addEventListener('click', () => api('nightNow'));
    $('limitsClose').addEventListener('click', () => openLimits(false));
    document.addEventListener('keydown', ev => { if (ev.key === 'Escape' && !$('limits').hidden) openLimits(false); });
    $('limitsForm').addEventListener('input', updateOutputs);
    $('limitsForm').addEventListener('submit', async ev => {
      ev.preventDefault();
      const f = ev.target;
      const num = v => (+v ? +v : null);
      await api('setGovernor', {
        vram_budget_gb: +f.vram_budget_gb.value,
        gpu_power_limit_w: num(f.gpu_power_limit_w.value),
        temp_limit_c: +f.temp_limit_c.value,
        cpu_quota_pct: num(f.cpu_quota_pct.value),
        ram_max_gb: num(f.ram_max_gb.value),
        max_concurrency: +f.max_concurrency.value,
        pause_when_running: f.pause_when_running.value.split(',').map(s => s.trim()).filter(Boolean),
      });
      toast('Limits saved.');
      openLimits(false);
      refresh();
    });
    document.querySelector('.routing').addEventListener('click', ev => {
      const b = ev.target.closest('button[data-mode]');
      if (b) api('setRouting', b.dataset.mode).then(refresh);
    });
    $('lobes').addEventListener('click', ev => {
      const l = ev.target.closest('[data-load]'), u = ev.target.closest('[data-unload]');
      if (l) api('loadModel', l.dataset.load);
      if (u) api('unloadModel', u.dataset.unload);
      const t = ev.target.closest('[data-toggle]');
      if (t) api('setEnabled', t.dataset.toggle, t.dataset.on === '1').then(refresh);
    });
    $('recheckBtn').addEventListener('click', async () => {
      await api('recheck');
      refresh();
    });
    $('pins').addEventListener('change', ev => {
      const s = ev.target.closest('select[data-pin]');
      if (s) api('pin', s.dataset.pin, s.value || null).then(refresh);
    });
    $('allowBtn').addEventListener('click', () => answer(true));
    $('alwaysBtn').addEventListener('click', () => answer(true, true));
    $('denyBtn').addEventListener('click', () => answer(false));
    $('reviewBtn').addEventListener('click', showChanges);
    $('steps').addEventListener('click', ev => {
      const b = ev.target.closest('[data-look]');
      if (!b) return;
      const l = S.looks[b.dataset.look];
      $('viewerImg').src = l.image;
      $('viewerCaption').textContent = `${l.stepId}, round ${l.round}: what ${l.model} saw at ${l.url}`;
      $('viewer').hidden = false;
      $('viewerClose').focus();
    });
    $('viewerClose').addEventListener('click', () => { $('viewer').hidden = true; });
    document.addEventListener('keydown', ev => { if (ev.key === 'Escape') $('viewer').hidden = true; });
    $('backBtn').addEventListener('click', showScan);
    $('diff').addEventListener('change', ev => { if (ev.target.matches('[data-hunk]')) updateMergeLabel(); });
    $('mergeBtn').addEventListener('click', async () => {
      const { all, picked } = pickedHunks();
      const r = all && picked.length < all ? await api('mergeHunks', S.runId, picked) : await api('merge', S.runId);
      toast(r.message);
      if (r.ok !== false && S.run) {
        S.run.closed = true; renderComposer();
        $('commitBox').hidden = false;
        $('commitMsg').value = '';
        $('commitMsg').placeholder = 'Writing a message from the changes…';
        const m = await api('commitMessage', S.runId).catch(() => null);
        if (m && !$('commitMsg').value) $('commitMsg').value = m.body ? `${m.subject}\n\n${m.body}` : m.subject;
        $('commitMsg').placeholder = 'What this change does';
      }
    });
    $('commitSkip').addEventListener('click', () => { $('commitBox').hidden = true; });
    $('commitBox').addEventListener('submit', async ev => {
      ev.preventDefault();
      const [subject, ...rest] = $('commitMsg').value.split('\n');
      const r = await tryApi('commit', subject, rest.join('\n').trim());
      if (r) { $('commitBox').hidden = true; toast(`Committed ${r.commit}.`); }
    });
    $('undoBtn').addEventListener('click', async () => {
      const r = await api('undo', S.runId);
      if (!r.ok) toast('There are no more steps to undo.');
      renderDiff(r.diff);
    });
    $('discardBtn').addEventListener('click', async () => {
      await api('discard', S.runId);
      if (S.run) S.run.closed = true;
      renderComposer();
      toast('Run discarded. Its branch and worktree are gone.');
      showScan();
    });
  }

  // ---- start --------------------------------------------------------------------
  Scan.init($('scan'));
  wire();
  if (!Ocadox.hasToken()) {
    toast('Open Ocadox with the link printed in your terminal; it includes the access token.');
  }
  Ocadox.on(onEvent);
  Ocadox.connect(ok => { if (!ok) toast('Lost connection to Ocadox. Reconnecting…'); });
  tryApi('machines').then(l => { if (l) renderRemote(l.filter(m => m.id !== 'local')); });
  refresh().then(loadAgents).then(loadKeep).then(loadWorkers).then(loadMessages).then(loadConnections);
  tryApi('commands').then(c => { if (c) S.commands = c; });
  tryApi('doctorLatest').then(r => { if (r) renderDoctor(r); });
  tryApi('github').then(g => { S.github = g; });
  // Images and video: set up a model set, pick what agents use.
  $('mediaList').addEventListener('click', async ev => {
    const b = ev.target.closest('[data-media-setup]');
    if (!b) return;
    b.disabled = true; b.textContent = 'Downloading…';
    if (await tryApi('mediaSetup', [b.dataset.mediaSetup])) $('mediaProgress').textContent = 'Starting the download…';
  });
  for (const [id, kind] of [['mediaImageQ', 'image'], ['mediaVideoQ', 'video']]) {
    $(id).addEventListener('change', () => tryApi('mediaQuality', kind, $(id).value));
  }
  $('regForm').addEventListener('submit', async ev => {
    ev.preventDefault();
    const q = $('regQ').value.trim();
    if (!q) return;
    $('regList').innerHTML = '<li class="hint">Searching…</li>';
    const r = await tryApi('mcpSearch', q);
    if (!r) { $('regList').innerHTML = ''; return; }
    $('regList').innerHTML = r.length ? r.map(s => `<li data-reg="${esc(s.name)}"><b>${esc(s.short)}</b> ${esc(s.description || '')}<div class="hint">${esc(s.name)}</div>
      ${s.ways.map(w => `<form class="media-q" data-way="${esc(w.how)}">${w.ask.map(q => `<label>${esc(q.key)} <input name="${esc(q.key)}" size="18" ${q.secret ? 'type="password"' : ''} autocomplete="off" spellcheck="false" placeholder="${esc(String(q.label).slice(0, 60))}" ${q.default == null ? 'required' : ''}></label>`).join('')}<button class="btn" ${w.ready ? '' : 'disabled'}>${w.how === 'hosted' ? 'Connect hosted' : `Install with ${esc(w.how)}`}</button>${w.ready ? '' : `<span class="hint"> ${esc(w.how)} isn't installed here</span>`}</form>`).join('')}</li>`).join('') : '<li class="hint">Nothing matches.</li>';
  });
  $('regList').addEventListener('submit', async ev => {
    const f = ev.target.closest('[data-way]');
    if (!f) return;
    ev.preventDefault();
    const name = f.closest('[data-reg]').dataset.reg;
    const b = f.querySelector('button'); b.disabled = true; b.textContent = 'Connecting…';
    const r = await tryApi('mcpInstall', name, f.dataset.way, Object.fromEntries(new FormData(f).entries()));
    b.disabled = false; b.textContent = 'Done';
    if (r) { toast(`Connected ${r.name}, ${r.tools} tools.`); loadConnections(); }
  });
  $('urlForm').addEventListener('submit', async ev => {
    ev.preventDefault();
    const d = Object.fromEntries(new FormData(ev.target).entries());
    if (!d.token) $('oauthNote').textContent = 'Connecting… if it needs you to sign in, your browser opens.';
    const r = await tryApi('connectionUrl', d.name, d.url, d.token);
    $('oauthNote').textContent = '';
    if (r) { toast(`Connected ${r.name}, ${r.tools} tools.`); ev.target.reset(); loadConnections(); }
  });
  $('connList').addEventListener('submit', async ev => {
    const f = ev.target.closest('[data-conn-form]');
    if (!f) return;
    ev.preventDefault();
    const id = f.closest('[data-conn]').dataset.conn;
    const secrets = Object.fromEntries(new FormData(f).entries());
    const b = f.querySelector('button'); b.disabled = true; b.textContent = 'Connecting…';
    const r = await tryApi('connectionAdd', id, secrets);
    b.disabled = false; b.textContent = 'Connect';
    if (r) { toast(`Connected, ${r.tools} tools.`); loadConnections(); }
  });
  $('connList').addEventListener('click', async ev => {
    if (ev.target.closest('[data-conn-login]')) {
      const id = ev.target.closest('[data-conn]').dataset.conn;
      $('oauthNote').textContent = `Signing in to ${id}: your browser opens.`;
      const r = await tryApi('connectionLogin', id);
      $('oauthNote').textContent = '';
      if (r) { toast(`Signed in to ${id}.`); loadConnections(); }
      return;
    }
    if (!ev.target.closest('[data-conn-remove]')) return;
    const id = ev.target.closest('[data-conn]').dataset.conn;
    if (await tryApi('connectionRemove', id)) loadConnections();
  });
  $('msgForm').addEventListener('submit', async ev => {
    ev.preventDefault();
    if (await tryApi('messagesToken', $('msgToken').value)) { $('msgToken').value = ''; toast('Saved. Now pair your phone.'); loadMessages(); }
  });
  $('msgPair').addEventListener('click', async () => {
    const r = await tryApi('messagesPair');
    if (r) $('msgStat').innerHTML = `Send <code>/pair ${esc(r.code)}</code> to your bot within 10 minutes.`;
  });
  $('workerList').addEventListener('click', ev => { const o = ev.target.closest('[data-open-desk]'); if (o) openFolder(o.dataset.openDesk); });
  $('workspace').addEventListener('click', openFolderPicker);
  $('folderClose').addEventListener('click', () => $('folderDialog').close());
  $('folderOpen').addEventListener('click', openPickedFolder);
  $('folderGo').addEventListener('submit', ev => { ev.preventDefault(); browseFolder($('folderPath').value.trim()); });
  $('folderUp').addEventListener('click', () => {
    const f = S.folder;
    if (!f) return;
    if (f.parent) { browseFolder(f.parent); return; }
    // The top of a drive on Windows: show the drives.
    $('folderHere').textContent = 'Drives';
    $('folderDirs').innerHTML = f.roots.map(d => folderRow({ name: d, path: d })).join('');
  });
  $('folderHome').addEventListener('click', () => S.folder && S.folder.home && browseFolder(S.folder.home));
  for (const id of ['folderDirs', 'folderRecent']) {
    $(id).addEventListener('click', ev => { const b = ev.target.closest('[data-folder]'); if (b) browseFolder(b.dataset.folder); });
  }
  $('workerForm').addEventListener('submit', async ev => {
    ev.preventDefault();
    const r = await tryApi('workerNew', $('wName').value, $('wTemplate').value);
    if (r) { toast(`Hired ${r.name}. Start a task with @${r.name}.`); $('wName').value = ''; loadWorkers(); loadAgents(); }
  });
  $('workerList').addEventListener('click', async ev => {
    const b = ev.target.closest('[data-w]');
    if (!b) return;
    const li = b.closest('[data-worker]'), name = li.dataset.worker, out = li.querySelector('[data-w-out]');
    const act = b.dataset.w;
    if (act === 'ask') {
      const task = prompt(`What should ${name} do in this project?`);
      if (task && await tryApi('workerAsk', name, task, false)) { toast(`${name} is on it.`); refresh(); }
    } else if (act === 'teach') {
      const note = prompt(`What should ${name} remember? (for example: "Save sound effects under audio/sfx/")`);
      if (note && await tryApi('workerTeach', name, note)) { toast(`${name} will remember that.`); loadWorkers(); }
    } else if (act === 'memory') {
      const m = await tryApi('workerMemory', name);
      if (m) out.innerHTML = m.notes.length ? '<ol>' + m.notes.map((n, i) => `<li>${esc(n)} <button class="btn" data-forget="${i + 1}" type="button">Forget</button></li>`).join('') + '</ol>' : 'Nothing learned yet.';
    } else if (act === 'routine') {
      const at = prompt(`What time should ${name} do it? (24-hour, like 09:00)`);
      if (!at) return;
      const days = prompt('Which days? (like mon,wed,fri; leave empty for every day)') || '';
      const task = prompt('What should it do?');
      if (task && await tryApi('workerRoutine', name, days, at, task)) { toast('Routine added. It runs while Ocadox is open.'); loadWorkers(); }
    } else if (act === 'desk') {
      const d = await tryApi('deskList', name);
      if (d) out.innerHTML = `<pre>${esc(d.text)}</pre><button class="btn" type="button" data-open-desk="${esc(d.dir)}">Open the folder</button>`;
    } else if (act === 'remove') {
      if (confirm(`Let ${name} go? Its memory and log are deleted.`) && await tryApi('workerRemove', name)) { loadWorkers(); loadAgents(); }
    }
  });
  $('workerList').addEventListener('click', async ev => {
    const f = ev.target.closest('[data-forget]');
    if (!f) return;
    const li = f.closest('[data-worker]');
    const name = li.dataset.worker;
    if (await tryApi('workerForget', name, Number(f.dataset.forget))) {
      await loadWorkers();
      const again = [...$('workerList').querySelectorAll('[data-worker]')].find(x => x.dataset.worker === name);
      again?.querySelector('[data-w="memory"]').click();
    }
  });
  // Terminals only work on the computer Ocadox runs on, so a phone doesn't offer them.
  if (!Ocadox.isDesktop && !['127.0.0.1', 'localhost'].includes(location.hostname)) $('termBtn').hidden = true;
  if (Ocadox.isDesktop) {
    $('termBox').hidden = false;
    $('termOpen').addEventListener('click', () => Ocadox.openTerminal().then(() => { $('termNote').textContent = ''; }).catch(e => { $('termNote').textContent = String(e.message || e); }));
    $('termShortcut').addEventListener('click', () => Ocadox.terminalShortcut().then(p => { $('termNote').textContent = `Made ${p}. Double-click it to open the terminal app on this project.`; }).catch(e => { $('termNote').textContent = String(e.message || e); }));
    $('cornerBox').hidden = false;
    api('state').then(st => { $('cornerOn').checked = st.corner_chat !== false; }).catch(() => {});
    $('cornerOn').addEventListener('change', () => Ocadox.setCornerChat($('cornerOn').checked).catch(e => toast(String(e.message || e))));
  }
  $('keepOn').addEventListener('click', async () => {
    const p = await api('keepPlan').catch(() => null);
    if (!p) return;
    $('keepOn').disabled = true; $('keepOn').textContent = 'Loading…';
    const r = await tryApi('keepModels', p.keep.map(m => m.id));
    $('keepOn').textContent = 'Keep these loaded';
    if (r) toast(r.failed.length ? `Couldn't load: ${r.failed.join('; ')}` : `Kept loaded: ${r.keep.map(m => m.id).join(', ')}.`);
    loadKeep(); refresh();
  });
  $('keepOff').addEventListener('click', async () => { if (await tryApi('keepModels', [])) toast('No models are kept loaded now.'); loadKeep(); refresh(); });
  $('audioList').addEventListener('click', async ev => {
    const b = ev.target.closest('[data-audio-setup]');
    if (!b) return;
    b.disabled = true; b.textContent = 'Setting up…';
    if (await tryApi('audioSetup', [b.dataset.audioSetup])) $('mediaProgress').textContent = 'Starting…';
  });
  $('musicForm').addEventListener('submit', async ev => { ev.preventDefault(); const r = await tryApi('setMusicUrl', $('musicUrl').value); if (r) { showAudio(r); toast(r.music ? 'Saved. Agents can make music.' : 'Saved.'); } });
  $('artForm').addEventListener('submit', async ev => { ev.preventDefault(); const r = await tryApi('setArtApp', $('artApp').value); if (r) { showArt(r); if (r.available) toast('Saved. Agents can paint with your art engine.'); } });
  $('copyBar').addEventListener('click', async ev => {
    const id = ev.target.id;
    if (id === 'copyMake') {
      ev.target.disabled = true; ev.target.textContent = 'Copying…';
      const r = await tryApi('copyMake');
      if (r) { toast(`Made a copy: ${r.copy}. Opening it.`); await openFolder(r.copy); }
      loadCopy();
    } else if (id === 'copyOpen') {
      openFolder(S.copy.copy);
    } else if (id === 'copyBack' || id === 'copyUpdate') {
      ev.target.disabled = true;
      const r = await tryApi(id);
      if (r) toast(r.commits ? `${id === 'copyBack' ? 'Brought back' : 'Got'} ${r.commits} commit${r.commits === 1 ? '' : 's'} (${r.files.length} file${r.files.length === 1 ? '' : 's'}).${id === 'copyBack' ? ' Files git doesn’t track stay in the copy.' : ''}` : 'Nothing new to bring over.');
      loadCopy();
    }
  });
  loadCopy();
  // Quiet stays as you left it.
  try { $('quietPick').checked = localStorage.getItem('ocadox.quiet') === '1'; } catch {}
  $('quietPick').addEventListener('change', () => { try { localStorage.setItem('ocadox.quiet', $('quietPick').checked ? '1' : '0'); } catch {} });
  // The Folder box suggests the project's folders.
  tryApi('folders').then(f => { if (f) $('folderList').innerHTML = f.map(x => `<option value="${esc(x)}">`).join(''); });
  setInterval(refresh, 8000);
})();
