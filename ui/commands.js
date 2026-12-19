// Renderer for the pipe output in Commands. Interactive terminal tabs use xterm.js.
window.commandOutput = function (out) {
  'use strict';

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
  // Each row holds its styled runs. Only split a run when a redraw cuts through it.
  const rows = [];
  const st = {};
  let row = 0, column = 0, first = 0, pieces = 0;
  let pending = '', returned = false;

  function addRow() {
    const node = document.createElement('span');
    if (rows.length) out.append('\n');
    out.append(node);
    rows.push({ node, width: 0 });
  }

  function split(line, at) {
    if (at >= line.width) return null;
    for (const span of line.node.children) {
      if (!at) return span;
      const chars = [...span.textContent];
      if (at < chars.length) {
        const tail = span.cloneNode(false);
        tail.textContent = chars.slice(at).join('');
        span.textContent = chars.slice(0, at).join('');
        span.after(tail);
        pieces++;
        return tail;
      }
      at -= chars.length;
    }
    return null;
  }

  function erase(line, end) {
    let span = split(line, column);
    const stop = split(line, end);
    while (span && span !== stop) {
      const next = span.nextElementSibling;
      span.remove();
      pieces--;
      span = next;
    }
    if (!stop) line.width = Math.min(column, line.width);
    return stop;
  }

  function put(text, cls) {
    if (!text) return;
    const line = rows[row];
    const end = column + [...text].length;
    const next = erase(line, returned ? line.width : end);
    returned = false;
    const span = document.createElement('span');
    if (cls) span.className = cls;
    if (st.fg) span.style.color = st.fg;
    if (st.bold) span.style.fontWeight = '700';
    if (st.dim) span.style.opacity = '.7';
    span.textContent = ' '.repeat(Math.max(0, column - line.width)) + text;
    line.node.insertBefore(span, next);
    pieces++;
    line.width = Math.max(line.width, end);
    column = end;
  }

  function write(text, cls) {
    const atEnd = out.scrollHeight - out.scrollTop - out.clientHeight < 40;
    if (!rows.length) addRow();
    // A read from the command's pipe can end anywhere inside a control sequence.
    text = pending + text;
    pending = text.match(/\x1b(?:\[[0-9;?]{0,64})?$/)?.[0] || '';
    text = text.slice(0, text.length - pending.length);
    const re = /\r|\n|\x1b\[([0-9;?]*)([A-Za-z])|\x1b\][^\x07]*\x07/g;
    let last = 0, m;
    while ((m = re.exec(text))) {
      put(text.slice(last, m.index), cls);
      if (m[0] === '\r') {
        // Defer the rewrite until text arrives so CRLF keeps the previous line.
        column = 0;
        returned = true;
      } else if (m[0] === '\n') {
        if (++row === rows.length) addRow();
        column = 0;
        returned = false;
      } else if (m[2] === 'm') sgr(m[1], st);
      else if (m[2] === 'K' && (!m[1] || m[1] === '0')) erase(rows[row], rows[row].width);
      else if (m[2] === 'A') {
        row = Math.max(first, row - (Number(m[1]) || 1));
        returned = false;
      }
      last = re.lastIndex;
    }
    put(text.slice(last), cls);

    // Keep scrollback bounded even for output with a lot of colour changes.
    while (rows.length + pieces > 4000) {
      if (rows.length === 1) {
        const oldest = rows[0].node.firstElementChild;
        const width = [...oldest.textContent].length;
        oldest.remove();
        pieces--;
        rows[0].width -= width;
        column = Math.max(0, column - width);
        continue;
      }
      const { node } = rows.shift();
      pieces -= node.childElementCount;
      node.nextSibling.remove(); // line break
      node.remove();
      first = Math.max(0, first - 1);
      if (row === 0) column = 0;
      else row--;
    }
    if (atEnd) out.scrollTop = out.scrollHeight;
  }

  // A new command must not move back into the previous command's output.
  function reset() {
    pending = '';
    returned = false;
    sgr('0', st);
    first = row = Math.max(0, rows.length - 1);
    column = rows[row]?.width || 0;
  }

  function clear() {
    out.textContent = '';
    rows.length = pieces = 0;
    reset();
  }

  return { write, reset, clear };
};
