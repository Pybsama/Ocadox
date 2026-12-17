// The Ocadox phone app's own screen: your paired PCs, and pairing a new one.
// Opening a PC loads the page its Ocadox serves (phone access); press back
// to come here again.
(function () {
  'use strict';
  const $ = id => document.getElementById(id);
  const T = window.__TAURI__ || null;
  const KEY = 'ocadox-pcs';

  const load = () => { try { return JSON.parse(localStorage.getItem(KEY) || '[]'); } catch (_) { return []; } };
  const save = pcs => { try { localStorage.setItem(KEY, JSON.stringify(pcs)); } catch (_) {} };
  const say = (text, err) => { $('status').textContent = text; $('status').classList.toggle('err', !!err); };
  const esc = s => String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  // Only your own computers: home network, Tailscale, *.local.
  function ownHost(h) {
    if (/\.(local|ts\.net)$/i.test(h)) return true;
    const m = h.match(/^(\d+)\.(\d+)\.\d+\.\d+$/);
    if (!m) return false;
    const [a, b] = [+m[1], +m[2]];
    return a === 10 || (a === 192 && b === 168) || (a === 172 && b >= 16 && b <= 31) || (a === 100 && b >= 64 && b <= 127);
  }

  // A link from the PC: http://<home>:<port>/?t=<token>[&away=<tailscale ip>]
  function parse(link) {
    let u;
    try { u = new URL(String(link).trim()); } catch (_) { throw new Error("That isn't an Ocadox link. Scan the code under Limits > Phone access on your PC."); }
    const token = u.searchParams.get('t');
    if (u.protocol !== 'http:' || !token) throw new Error("That isn't an Ocadox phone-access link. Scan the code under Limits > Phone access on your PC.");
    if (!ownHost(u.hostname)) throw new Error(`${u.hostname} isn't on your home network or Tailscale, so the app won't connect to it.`);
    const port = u.port || '80';
    const away = u.searchParams.get('away');
    return {
      home: `http://${u.hostname}:${port}`,
      away: away && ownHost(away) ? `http://${away}:${port}` : '',
      token,
    };
  }

  function add(link) {
    const pc = parse(link);
    const pcs = load();
    const same = pcs.find(p => p.token === pc.token || p.home === pc.home);
    if (same) Object.assign(same, pc);
    else pcs.push({ ...pc, name: `PC at ${new URL(pc.home).hostname}` });
    save(pcs);
    render();
    return same || pcs[pcs.length - 1];
  }

  // Is Ocadox answering there? (A quick look, so a dead address doesn't hang.)
  async function reachable(base) {
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), 2500);
    try { await fetch(`${base}/manifest.webmanifest`, { mode: 'no-cors', cache: 'no-store', signal: ctl.signal }); return true; }
    catch (_) { return false; }
    finally { clearTimeout(timer); }
  }

  async function askNotifications() {
    try {
      const n = T && T.notification;
      if (n && !(await n.isPermissionGranted())) await n.requestPermission();
    } catch (_) {}
  }

  async function open(pc) {
    say(`Connecting to ${pc.name}…`);
    await askNotifications();
    for (const base of [pc.home, pc.away].filter(Boolean)) {
      if (await reachable(base)) {
        sessionStorage.setItem('ocadox-opened', '1');
        location.href = `${base}/m?t=${encodeURIComponent(pc.token)}`;
        return;
      }
    }
    say(pc.away
      ? `Couldn't reach ${pc.name} at home or over Tailscale. Check that Ocadox is running there with phone access on, and that Tailscale is connected on both.`
      : `Couldn't reach ${pc.name}. Check that you're on the same Wi-Fi and that Ocadox is running there with phone access on. To use it away from home, set up Tailscale (below).`, true);
  }

  function render() {
    const pcs = load();
    $('pcsBox').hidden = !pcs.length;
    $('addTitle').textContent = pcs.length ? 'Pair another PC' : 'Pair with your PC';
    $('pcs').innerHTML = pcs.map((p, i) => `<li class="pc">
      <button type="button" class="open" data-open="${i}"><span class="name">${esc(p.name)}</span><span class="where">${esc(new URL(p.home).host)}${p.away ? ' · Tailscale too' : ''}</span></button>
      <button type="button" class="more" data-rename="${i}">Rename</button>
      <button type="button" class="more" data-remove="${i}">Remove</button>
    </li>`).join('');
  }

  $('pcs').addEventListener('click', ev => {
    const b = ev.target.closest('button');
    if (!b) return;
    const pcs = load();
    if (b.dataset.open) open(pcs[+b.dataset.open]);
    else if (b.dataset.rename) {
      // Rename in place: the name becomes a text box.
      const i = +b.dataset.rename;
      const li = b.closest('.pc');
      li.innerHTML = `<form class="rename" data-i="${i}"><input aria-label="Name this PC" maxlength="40" value="${esc(pcs[i].name)}"><button class="more" type="submit">Save</button></form>`;
      li.querySelector('input').focus();
    } else if (b.dataset.remove) {
      // Two taps, so a stray one doesn't remove it.
      const i = +b.dataset.remove;
      if (b.dataset.armed !== '1') { b.dataset.armed = '1'; b.textContent = 'Tap again to remove'; setTimeout(() => render(), 4000); return; }
      const pc = pcs[i];
      pcs.splice(i, 1); save(pcs); render();
      say(`Removed ${pc.name}. Scan its code to pair it again.`);
    }
  });

  $('pcs').addEventListener('submit', ev => {
    ev.preventDefault();
    const f = ev.target.closest('form.rename');
    if (!f) return;
    const pcs = load();
    const name = f.querySelector('input').value.trim();
    if (name) { pcs[+f.dataset.i].name = name.slice(0, 40); save(pcs); }
    render();
  });

  $('scan').addEventListener('click', async () => {
    const bs = T && T.barcodeScanner;
    if (!bs && !(T && T.core)) { say('Scanning needs the Ocadox app on your phone. Paste the link instead.', true); return; }
    $('scan').disabled = true;
    try {
      let r;
      if (bs) {
        const perm = await bs.requestPermissions();
        if (perm !== 'granted') throw new Error('Ocadox needs the camera to scan the code. Allow it in Android settings, or paste the link instead.');
        r = await bs.scan({ windowed: false, formats: [bs.Format ? bs.Format.QRCode : 'QR_CODE'] });
      } else {
        r = await T.core.invoke('plugin:barcode-scanner|scan', { windowed: false, formats: ['QR_CODE'] });
      }
      const pc = add(r.content);
      say(`Paired with ${pc.name}.`);
      open(pc);
    } catch (e) {
      say(e && e.message ? e.message : 'The scan was cancelled.', true);
    } finally {
      $('scan').disabled = false;
    }
  });

  $('pasteForm').addEventListener('submit', ev => {
    ev.preventDefault();
    try {
      const pc = add($('paste').value);
      $('paste').value = '';
      say(`Paired with ${pc.name}.`);
      open(pc);
    } catch (e) { say(e.message, true); }
  });

  render();
  // With one PC, go straight to it when the app starts (not when you press back).
  const pcs = load();
  if (pcs.length === 1 && !sessionStorage.getItem('ocadox-opened')) open(pcs[0]);
})();
