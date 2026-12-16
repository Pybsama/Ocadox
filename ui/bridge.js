// Transport between the UI and Lobe's Rust engine.
//
// Desktop (Tauri): calls are invoke('lobe_call', {method, args}); events
// arrive in batches as the 'lobe-event' event.
// Browser mode (lobe serve): calls are POST /api/<method>, events are SSE.
(function () {
  'use strict';

  const listeners = [];

  function dispatch(events) {
    for (const e of events) {
      for (const fn of listeners) {
        try { fn(e); } catch (err) { console.error(err); }
      }
    }
  }

  const tauri = window.__TAURI__;
  // The desktop app serves this page itself (tauri://localhost, or
  // http://tauri.localhost on Windows). The Lobe phone app also has Tauri,
  // but shows this page from your PC over the network: it talks to Lobe
  // like a browser does, and uses Tauri only for notifications.
  const own = location.protocol === 'tauri:' || location.hostname === 'tauri.localhost';
  const isDesktop = !!(tauri && tauri.core) && own;
  const isPhoneApp = !!(tauri && tauri.core) && !own;
  let token = '';

  if (!isDesktop) {
    const fromUrl = new URLSearchParams(location.search).get('t');
    // Kept per device, so a phone's home-screen icon still works after the link's token is stripped.
    try {
      if (fromUrl) localStorage.setItem('lobe-token', fromUrl);
      token = fromUrl || localStorage.getItem('lobe-token') || sessionStorage.getItem('lobe-token') || '';
    } catch (_) {
      token = fromUrl || '';
    }
    if (fromUrl) history.replaceState(null, '', location.pathname);
  }

  async function call(method, ...args) {
    if (isDesktop) {
      try {
        return await tauri.core.invoke('lobe_call', { method, args });
      } catch (e) {
        throw new Error(typeof e === 'string' ? e : (e && e.message) || 'Request failed');
      }
    }
    const res = await fetch('/api/' + method, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Lobe-Token': token },
      body: JSON.stringify(args),
    });
    const body = await res.json();
    if (!body.ok) throw new Error(body.error || 'Request failed');
    return body.result;
  }

  function connect(onStatus) {
    if (isDesktop) {
      tauri.event.listen('lobe-event', ev => dispatch(ev.payload));
      onStatus(true);
      return;
    }
    let es;
    const open = () => {
      es = new EventSource('/events?t=' + encodeURIComponent(token));
      es.onopen = () => onStatus(true);
      es.onmessage = m => dispatch([JSON.parse(m.data)]);
      es.onerror = () => { onStatus(false); es.close(); setTimeout(open, 1500); };
    };
    open();
  }

  window.Lobe = {
    call,
    connect,
    on: fn => listeners.push(fn),
    hasToken: () => isDesktop || token !== '',
    installUpdate: () => tauri.core.invoke('app_update_install'),
    // Reopen the desktop app on another folder (a copy of the project).
    openFolder: (path) => tauri.core.invoke('open_folder', { path }),
    // The corner chat (desktop only).
    isDesktop,
    isPhoneApp,
    // A notification on the phone (the Lobe phone app only).
    notify: async (title, body) => {
      if (!isPhoneApp) return;
      try {
        const n = tauri.notification;
        if (n) {
          let ok = await n.isPermissionGranted();
          if (!ok) ok = (await n.requestPermission()) === 'granted';
          if (ok) n.sendNotification({ title, body });
        } else {
          await tauri.core.invoke('plugin:notification|notify', { options: { title, body } });
        }
      } catch (_) { /* notifications are a nicety */ }
    },
    miniOpen: (open) => tauri.core.invoke('mini_open', { open }),
    miniDrag: () => tauri.core.invoke('mini_drag'),
    onMiniShrink: (f) => tauri.event.listen('mini-shrink', () => f()),
    showMain: () => tauri.core.invoke('show_main'),
    setCornerChat: (on) => tauri.core.invoke('set_corner_chat', { on }),
    openTerminal: () => tauri.core.invoke('open_terminal'),
    terminalShortcut: () => tauri.core.invoke('terminal_shortcut'),
  };
})();
