// The scan: an axial brain slice where each lobe is a model. Models light up
// in the scanner's hot ramp while they work, glow cold blue while idle in VRAM,
// and show as a dashed outline when not loaded. Routing decisions travel from
// the frontal lobe (the brain/planner) to the lobe that got the step. The ring
// around the skull is VRAM: one arc per loaded model, out of the budget.
(function () {
  'use strict';

  const ANCHORS = {
    plan: [0, -0.6],
    reason: [0.48, -0.16],
    code: [-0.48, -0.1],
    fast: [0.4, 0.44],
    vision: [0, 0.7],
  };
  const SKILL_ORDER = ['plan', 'code', 'reason', 'vision', 'fast'];
  const C = {
    rule: '#2b3a73', ruleStrong: '#3d4f92', bone: '#ece6d8', boneDim: '#a6aed0',
    hot1: '#ffe45c', hot2: '#ff9a2e', hot3: '#e8412f', cold: '#4fa3e0', coldDim: '#2d5e8f', field: '#152048',
  };
  const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;

  let cv, ctx, W = 0, H = 0, dpr = 1, geo = null, texture = null;
  let lobes = new Map(); // id -> {id, skill, x, y, heat, target, state, spark}
  let pulses = [];
  let vram = { used: 0, budget: 1, parts: [] };
  let lastDraw = 0;

  function primarySkill(skills) {
    let best = 'code', score = -1;
    for (const s of SKILL_ORDER) {
      const v = skills[s] || 0;
      if (v > score) { score = v; best = s; }
    }
    return best;
  }

  function outlineR(theta) {
    // Slightly egg-shaped, with notches front and back for the midline.
    const front = Math.exp(-Math.pow((theta + Math.PI / 2) * 3.2, 2)) * 0.06;
    const back = Math.exp(-Math.pow((theta - Math.PI / 2) * 3.4, 2)) * 0.05;
    return 1 + 0.025 * Math.sin(theta * 3) - front - back;
  }

  function point(theta, scale, wobble, freq, phase) {
    const r = outlineR(theta) * scale + (wobble ? wobble * Math.sin(theta * freq + phase) : 0);
    return [geo.cx + Math.cos(theta) * r * geo.rx, geo.cy + Math.sin(theta) * r * geo.ry];
  }

  function resize() {
    const rect = cv.getBoundingClientRect();
    dpr = window.devicePixelRatio || 1;
    W = Math.max(1, rect.width); H = Math.max(1, rect.height);
    cv.width = Math.round(W * dpr); cv.height = Math.round(H * dpr);
    const rx = Math.min(W * 0.27, H * 0.3);
    geo = { cx: W / 2, cy: H / 2 + H * 0.01, rx, ry: rx * 1.2 };
    buildTexture();
    placeLobes();
    draw(performance.now(), true);
  }

  // Static layer: skull, cortex folds and ventricles. Drawn once per resize.
  function buildTexture() {
    texture = document.createElement('canvas');
    texture.width = cv.width; texture.height = cv.height;
    const t = texture.getContext('2d');
    t.scale(dpr, dpr);

    // Crosshair like a scanner viewer.
    t.strokeStyle = C.rule; t.lineWidth = 1; t.setLineDash([2, 6]);
    t.beginPath(); t.moveTo(0, geo.cy); t.lineTo(W, geo.cy); t.moveTo(geo.cx, 0); t.lineTo(geo.cx, H); t.stroke();
    t.setLineDash([]);

    const path = (scale, wobble, freq, phase) => {
      t.beginPath();
      for (let i = 0; i <= 360; i++) {
        const th = (i / 360) * Math.PI * 2 - Math.PI;
        const [x, y] = point(th, scale, wobble, freq, phase);
        i ? t.lineTo(x, y) : t.moveTo(x, y);
      }
      t.closePath();
    };

    // Skull.
    path(1.09, 0, 0, 0); t.strokeStyle = C.ruleStrong; t.lineWidth = 3; t.stroke();
    // Brain tissue.
    path(1.0, 0.012, 23, 0.3); t.fillStyle = '#1b2a5e'; t.fill();
    t.strokeStyle = C.ruleStrong; t.lineWidth = 1.2; t.stroke();
    // Folds: nested wobbly contours.
    t.lineWidth = 1;
    for (let k = 1; k <= 7; k++) {
      const s = 1 - k * 0.1;
      t.globalAlpha = 0.55 - k * 0.04;
      path(s, 0.035 - k * 0.002, 17 + k * 3, k * 1.7);
      t.strokeStyle = C.rule; t.stroke();
    }
    t.globalAlpha = 1;
    // Midline fissure.
    t.strokeStyle = C.ruleStrong; t.lineWidth = 1.5;
    t.beginPath();
    t.moveTo(geo.cx, geo.cy - geo.ry * 0.95); t.bezierCurveTo(geo.cx + 4, geo.cy - geo.ry * 0.5, geo.cx - 4, geo.cy - geo.ry * 0.2, geo.cx, geo.cy - geo.ry * 0.12);
    t.moveTo(geo.cx, geo.cy + geo.ry * 0.92); t.bezierCurveTo(geo.cx - 3, geo.cy + geo.ry * 0.6, geo.cx + 3, geo.cy + geo.ry * 0.4, geo.cx, geo.cy + geo.ry * 0.3);
    t.stroke();
    // Ventricles.
    t.fillStyle = '#121b40';
    for (const side of [-1, 1]) {
      t.beginPath();
      t.ellipse(geo.cx + side * geo.rx * 0.1, geo.cy - geo.ry * 0.02, geo.rx * 0.06, geo.ry * 0.2, side * 0.18, 0, Math.PI * 2);
      t.fill();
    }
  }

  function placeLobes() {
    if (!geo) return;
    const bySkill = {};
    for (const l of lobes.values()) (bySkill[l.skill] ||= []).push(l);
    for (const [skill, list] of Object.entries(bySkill)) {
      const [ax, ay] = ANCHORS[skill] || [0, 0];
      list.sort((a, b) => a.id.localeCompare(b.id));
      list.forEach((l, i) => {
        const n = list.length;
        // Start at the top so two models stack vertically and their labels don't collide.
        const ang = n === 1 ? 0 : (i / n) * Math.PI * 2 - Math.PI / 2;
        const off = n === 1 ? 0 : Math.min(0.16 + 0.03 * n, 0.32);
        l.x = geo.cx + (ax + Math.cos(ang) * off) * geo.rx;
        l.y = geo.cy + (ay + Math.sin(ang) * off) * geo.ry;
      });
    }
  }

  function heatColor(h, alpha) {
    // Below 0.4: idle blue. Above: the hot ramp, orange to yellow.
    let c;
    if (h < 0.4) c = mix(C.coldDim, C.cold, h / 0.4);
    else if (h < 0.75) c = mix(C.hot3, C.hot2, (h - 0.4) / 0.35);
    else c = mix(C.hot2, C.hot1, (h - 0.75) / 0.25);
    return `rgba(${c[0]},${c[1]},${c[2]},${alpha})`;
  }
  function hex(h) { return [parseInt(h.slice(1, 3), 16), parseInt(h.slice(3, 5), 16), parseInt(h.slice(5, 7), 16)]; }
  function mix(a, b, t) { const A = hex(a), B = hex(b); t = Math.max(0, Math.min(1, t)); return A.map((v, i) => Math.round(v + (B[i] - v) * t)); }

  function draw(now, force) {
    if (!ctx || !geo) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, W, H);
    ctx.drawImage(texture, 0, 0, W, H);

    drawRing();

    // Activation.
    ctx.globalCompositeOperation = 'lighter';
    for (const l of lobes.values()) {
      l.heat += (l.target - l.heat) * (reduced ? 1 : 0.06);
      let h = l.heat;
      if (l.state === 'loading' && !reduced) h = 0.45 + 0.15 * Math.sin(now / 180);
      if (h < 0.02) continue;
      const base = geo.rx * (0.16 + h * 0.12);
      const blobs = reduced ? 1 : 3;
      for (let i = 0; i < blobs; i++) {
        const jx = reduced ? 0 : Math.sin(now / (700 + i * 230) + i * 2) * base * 0.18;
        const jy = reduced ? 0 : Math.cos(now / (900 + i * 170) + i) * base * 0.18;
        const r = base * (1 - i * 0.18);
        const g = ctx.createRadialGradient(l.x + jx, l.y + jy, 0, l.x + jx, l.y + jy, r);
        g.addColorStop(0, heatColor(h < 0.4 ? Math.min(0.39, h + 0.08) : Math.min(1, h + 0.1), 0.85 / blobs + 0.15));
        g.addColorStop(0.45, heatColor(h * 0.8, 0.35 / blobs + 0.05));
        g.addColorStop(1, heatColor(h * 0.5, 0));
        ctx.fillStyle = g;
        ctx.beginPath(); ctx.arc(l.x + jx, l.y + jy, r, 0, Math.PI * 2); ctx.fill();
      }
    }
    ctx.globalCompositeOperation = 'source-over';

    // Unloaded lobes: dashed outline.
    for (const l of lobes.values()) {
      if (l.state !== 'unloaded' || l.heat > 0.05) continue;
      ctx.strokeStyle = C.ruleStrong; ctx.setLineDash([3, 4]); ctx.lineWidth = 1;
      ctx.beginPath(); ctx.arc(l.x, l.y, geo.rx * 0.11, 0, Math.PI * 2); ctx.stroke();
      ctx.setLineDash([]);
    }

    drawPulses(now);

    // Sparks: repaired tool calls.
    for (const l of lobes.values()) {
      if (!l.spark) continue;
      const age = (now - l.spark) / 900;
      if (age > 1) { l.spark = 0; continue; }
      ctx.strokeStyle = `rgba(79,163,224,${1 - age})`; ctx.lineWidth = 1.5;
      const r = geo.rx * (0.12 + age * 0.12);
      ctx.beginPath(); ctx.arc(l.x, l.y, r, 0, Math.PI * 2); ctx.stroke();
    }

    // Labels.
    ctx.textAlign = 'center'; ctx.textBaseline = 'top';
    for (const l of lobes.values()) {
      const active = l.state === 'working' || l.state === 'loading';
      ctx.font = `${active ? 500 : 400} ${lobes.size > 8 ? 11 : 12}px "Schibsted Grotesk", system-ui, sans-serif`;
      const label = l.id;
      const y = l.y + geo.rx * 0.13;
      const w = ctx.measureText(label).width + 8;
      ctx.fillStyle = 'rgba(21,32,72,0.72)';
      ctx.fillRect(l.x - w / 2, y - 1, w, 17);
      ctx.fillStyle = active ? C.bone : C.boneDim;
      ctx.fillText(label, l.x, y + 1);
    }
    lastDraw = now;
  }

  function drawRing() {
    const R = 1.17, lw = 6;
    const ell = (a0, a1, color, width) => {
      ctx.beginPath();
      ctx.ellipse(geo.cx, geo.cy, geo.rx * R, geo.ry * R, 0, a0, a1);
      ctx.strokeStyle = color; ctx.lineWidth = width; ctx.stroke();
    };
    const start = -Math.PI / 2;
    ell(0, Math.PI * 2, C.rule, lw);
    let a = start;
    for (const p of vram.parts) {
      const sweep = Math.min(1, p.gb / vram.budget) * Math.PI * 2;
      const l = lobes.get(p.id);
      const h = l ? Math.max(l.heat, 0.25) : 0.25;
      ell(a + 0.01, a + sweep - 0.01, heatColor(h, 0.95), lw);
      a += sweep;
    }
    // Budget mark at the top.
    ctx.strokeStyle = C.bone; ctx.lineWidth = 1.5;
    const x = geo.cx, y = geo.cy - geo.ry * R;
    ctx.beginPath(); ctx.moveTo(x, y - 8); ctx.lineTo(x, y + 8); ctx.stroke();
  }

  function drawPulses(now) {
    pulses = pulses.filter(p => now - p.t0 < p.dur + 600);
    for (const p of pulses) {
      const a = lobes.get(p.from), b = lobes.get(p.to);
      if (!a || !b || a === b) continue;
      const t = Math.min(1, (now - p.t0) / p.dur);
      const fade = t < 1 ? 1 : 1 - (now - p.t0 - p.dur) / 600;
      const mx = (a.x + b.x) / 2 + (geo.cx - (a.x + b.x) / 2) * 0.6;
      const my = (a.y + b.y) / 2 + (geo.cy - (a.y + b.y) / 2) * 0.6;
      const at = s => [(1 - s) * (1 - s) * a.x + 2 * (1 - s) * s * mx + s * s * b.x, (1 - s) * (1 - s) * a.y + 2 * (1 - s) * s * my + s * s * b.y];
      ctx.lineWidth = 2; ctx.strokeStyle = `rgba(255,154,46,${0.7 * fade})`;
      ctx.beginPath();
      for (let i = 0; i <= 40; i++) {
        const s = (i / 40) * t;
        const [x, y] = at(s);
        i ? ctx.lineTo(x, y) : ctx.moveTo(x, y);
      }
      ctx.stroke();
      const [hx, hy] = at(t);
      ctx.fillStyle = `rgba(255,228,92,${fade})`;
      ctx.beginPath(); ctx.arc(hx, hy, 4, 0, Math.PI * 2); ctx.fill();
    }
  }

  function loop(now) {
    const animating = pulses.length || [...lobes.values()].some(l => Math.abs(l.target - l.heat) > 0.01 || l.state === 'working' || l.state === 'loading' || l.spark);
    if (animating || now - lastDraw > 250) draw(now);
    requestAnimationFrame(loop);
  }

  window.Scan = {
    init(canvas) {
      cv = canvas; ctx = cv.getContext('2d');
      new ResizeObserver(resize).observe(cv);
      requestAnimationFrame(loop);
    },
    setModels(models) {
      const seen = new Set();
      for (const m of models) {
        seen.add(m.id);
        let l = lobes.get(m.id);
        if (!l) { l = { id: m.id, heat: 0, target: 0, state: 'unloaded', spark: 0 }; lobes.set(m.id, l); }
        l.skill = primarySkill(m.skills || {});
      }
      for (const id of [...lobes.keys()]) if (!seen.has(id)) lobes.delete(id);
      placeLobes();
    },
    setState(id, state) {
      const l = lobes.get(id);
      if (!l) return;
      l.state = state;
      l.target = { working: 1, loading: 0.55, resident: 0.3, unloaded: 0 }[state] ?? 0;
    },
    setVram(used, budget, parts) { vram = { used, budget: Math.max(budget, 0.1), parts }; },
    pulse(fromId, toId) {
      if (fromId && toId && fromId !== toId) pulses.push({ from: fromId, to: toId, t0: performance.now(), dur: reduced ? 1 : 700 });
    },
    spark(id) { const l = lobes.get(id); if (l && !reduced) l.spark = performance.now(); },
  };
})();
