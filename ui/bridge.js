// Transport between the UI and Lobe's PHP engine.
//
// Desktop (Boson): calls go through the bound function lobeBridge.call and
// answers come back through window.lobeResolve; events arrive in batches
// through window.lobeEvents.
// Browser mode (lobe serve): calls are POST /api/<method>, events are SSE.
(function () {
  'use strict';

  const listeners = [];
  const pending = new Map();
  let seq = 0;

  function dispatch(events) {
    for (const e of events) {
      for (const fn of listeners) {
        try { fn(e); } catch (err) { console.error(err); }
      }
    }
  }

  const isDesktop = location.protocol === 'lobe:';
  let token = '';

  if (isDesktop) {
    window.lobeEvents = dispatch;
    window.lobeResolve = function (id, ok, result) {
      const p = pending.get(id);
      if (!p) return;
      pending.delete(id);
      ok ? p.resolve(result) : p.reject(new Error(result));
    };
  } else {
    const fromUrl = new URLSearchParams(location.search).get('t');
    try {
      if (fromUrl) sessionStorage.setItem('lobe-token', fromUrl);
      token = fromUrl || sessionStorage.getItem('lobe-token') || '';
    } catch (_) {
      token = fromUrl || '';
    }
    if (fromUrl) history.replaceState(null, '', location.pathname);
  }

  function whenBound() {
    return new Promise(resolve => {
      const check = () => (window.lobeBridge && window.lobeBridge.call) ? resolve() : setTimeout(check, 20);
      check();
    });
  }

  async function call(method, ...args) {
    if (isDesktop) {
      await whenBound();
      const id = 'c' + (++seq);
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        window.lobeBridge.call(id, method, args);
      });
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
    if (isDesktop) { onStatus(true); return; }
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
  };
})();
