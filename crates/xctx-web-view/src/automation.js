// Installed by xctx at document start in every page of the browser panes. It gives the agent a way to read and
// drive the page (`window.__xctx.call(name, args)`) and keeps the console and network activity it can report.
// Nothing here runs unless xctx calls it; the page's own code is only observed (console, fetch, XHR), never changed.
(() => {
  if (window.__xctx) return;
  const MAX_LOG = 300, MAX_TEXT = 1500, MAX_SNAPSHOT = 40000;
  const con = [], net = [];
  const clip = (s, n = MAX_TEXT) => { s = String(s); return s.length > n ? s.slice(0, n) + '…' : s; };
  const fmt = (v) => {
    if (typeof v === 'string') return v;
    if (v instanceof Error) return v.stack || String(v);
    try { return JSON.stringify(v); } catch { return String(v); }
  };
  const push = (list, item) => { list.push(item); if (list.length > MAX_LOG) list.shift(); };

  // ---- what the page logs and fetches
  for (const level of ['log', 'info', 'warn', 'error', 'debug']) {
    const original = console[level];
    console[level] = function (...args) {
      try { push(con, { level, text: clip(args.map(fmt).join(' ')) }); } catch {}
      return original.apply(this, args);
    };
  }
  addEventListener('error', (e) => {
    // A masked cross-origin error ("Script error.", no file) says nothing; skip it.
    if (e.message === 'Script error.' && !e.filename) return;
    push(con, { level: 'exception', text: clip((e.message || 'error') + (e.filename ? ` (${e.filename}:${e.lineno})` : '')) });
  });
  addEventListener('unhandledrejection', (e) => push(con, { level: 'exception', text: clip('unhandled rejection: ' + fmt(e.reason)) }));
  const originalFetch = window.fetch;
  if (originalFetch) {
    window.fetch = function (input, init) {
      const url = clip(typeof input === 'string' ? input : (input && input.url) || String(input), 500);
      const method = (init && init.method) || (input && input.method) || 'GET';
      const started = Date.now();
      return originalFetch.apply(this, arguments).then(
        (r) => { push(net, { type: 'fetch', method, url, status: r.status, ms: Date.now() - started }); return r; },
        (err) => { push(net, { type: 'fetch', method, url, status: null, error: clip(err), ms: Date.now() - started }); throw err; },
      );
    };
  }
  const xhr = XMLHttpRequest.prototype, xhrOpen = xhr.open, xhrSend = xhr.send;
  xhr.open = function (method, url) { this.__xctx = { method, url: clip(url, 500) }; return xhrOpen.apply(this, arguments); };
  xhr.send = function () {
    const info = this.__xctx || {}, started = Date.now();
    this.addEventListener('loadend', () => push(net, { type: 'xhr', method: info.method, url: info.url, status: this.status || null, ms: Date.now() - started }));
    return xhrSend.apply(this, arguments);
  };

  // ---- elements the agent can name: `e1`, `e2`… handed out by `snapshot`, valid until the page changes them
  const byUid = new Map(), uidOfEl = new WeakMap();
  let nextUid = 1;
  const uidFor = (el) => {
    let uid = uidOfEl.get(el);
    if (!uid) { uid = 'e' + nextUid++; uidOfEl.set(el, uid); byUid.set(uid, new WeakRef(el)); }
    return uid;
  };
  const element = (uid) => {
    const el = byUid.get(String(uid))?.deref();
    if (!el || !el.isConnected) throw new Error(`no element ${uid}: take a new snapshot`);
    return el;
  };
  const visible = (el) => {
    const s = getComputedStyle(el);
    if (s.display === 'none' || s.visibility === 'hidden' || +s.opacity === 0) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const text = (s, n = 80) => clip(String(s || '').replace(/\s+/g, ' ').trim(), n);

  const INTERACTIVE = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=radio],[role=tab],[role=menuitem],[role=switch],[role=option],[role=combobox],[role=textbox],[role=slider],[contenteditable=""],[contenteditable=true],[onclick],[tabindex]:not([tabindex="-1"])';
  const LANDMARK = { NAV: 'navigation', MAIN: 'main', HEADER: 'banner', FOOTER: 'contentinfo', ASIDE: 'complementary', FORM: 'form', SECTION: 'region', DIALOG: 'dialog', TABLE: 'table', UL: 'list', OL: 'list' };
  const inputRole = (el) => ({ checkbox: 'checkbox', radio: 'radio', button: 'button', submit: 'button', reset: 'button', range: 'slider', search: 'searchbox' })[el.type] || 'textbox';
  const roleOf = (el) => {
    const explicit = el.getAttribute('role');
    if (explicit) return explicit;
    switch (el.tagName) {
      case 'A': return 'link'; case 'BUTTON': case 'SUMMARY': return 'button'; case 'INPUT': return inputRole(el);
      case 'SELECT': return 'combobox'; case 'TEXTAREA': return 'textbox'; case 'IMG': return 'img';
      case 'H1': case 'H2': case 'H3': case 'H4': case 'H5': case 'H6': return 'heading';
      default: return LANDMARK[el.tagName] || (el.isContentEditable ? 'textbox' : 'generic');
    }
  };
  const nameOf = (el) => {
    const label = el.getAttribute('aria-label');
    if (label) return text(label);
    const by = el.getAttribute('aria-labelledby');
    if (by) { const t = by.split(/\s+/).map((id) => document.getElementById(id)?.textContent || '').join(' '); if (text(t)) return text(t); }
    if (el.labels && el.labels.length) return text(el.labels[0].textContent);
    return text(el.getAttribute('alt') || el.innerText || el.value || el.getAttribute('title') || el.getAttribute('placeholder') || '');
  };

  // ---- snapshot: the page as a short outline, interactive elements tagged with their uid
  const snapshot = () => {
    const lines = [];
    let size = 0, cut = false;
    const emit = (depth, line) => {
      if (cut) return;
      size += line.length + 1;
      if (size > MAX_SNAPSHOT) { cut = true; lines.push('… (snapshot truncated; scroll or narrow it with evaluate)'); return; }
      lines.push('  '.repeat(depth) + line);
    };
    const walk = (node, depth) => {
      if (cut) return;
      if (node.nodeType === Node.TEXT_NODE) {
        const t = text(node.textContent, 200);
        if (t) emit(depth, `text "${t}"`);
        return;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) return;
      const el = node;
      if (['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'SVG', 'PATH'].includes(el.tagName.toUpperCase())) return;
      if (!visible(el) && el.tagName !== 'BODY') return;
      const role = roleOf(el);
      if (el.matches(INTERACTIVE)) {
        let line = `uid=${uidFor(el)} ${role} "${nameOf(el)}"`;
        if ('value' in el && el.value && !['button', 'submit', 'checkbox', 'radio'].includes(el.type)) line += ` value="${text(el.value, 80)}"`;
        if (el.checked) line += ' checked';
        if (el.disabled) line += ' disabled';
        if (el.tagName === 'A') line += ` href=${clip(el.getAttribute('href'), 100)}`;
        if (el.tagName === 'SELECT') line += ` options=[${[...el.options].slice(0, 12).map((o) => text(o.text, 30)).join(' | ')}]`;
        emit(depth, line);
        return;
      }
      if (role === 'img') { const alt = text(el.getAttribute('alt')); if (alt) emit(depth, `img "${alt}"`); return; }
      const structural = role !== 'generic';
      if (structural) emit(depth, role === 'heading' ? `heading level=${el.tagName[1]} "${text(el.textContent, 100)}"` : `${role}${el.getAttribute('aria-label') ? ` "${text(el.getAttribute('aria-label'))}"` : ''}`);
      if (el.tagName === 'IFRAME') { emit(depth, `iframe src=${clip(el.getAttribute('src'), 100)}`); return; }
      if (role === 'heading') return;
      for (const child of (el.shadowRoot || el).childNodes) walk(child, structural ? depth + 1 : depth);
    };
    walk(document.body || document.documentElement, 0);
    return {
      url: location.href, title: document.title,
      viewport: { width: innerWidth, height: innerHeight, scrollX: Math.round(scrollX), scrollY: Math.round(scrollY), pageHeight: document.documentElement.scrollHeight },
      outline: lines.join('\n'),
    };
  };

  // ---- input
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const center = (el) => {
    el.scrollIntoView({ block: 'center', inline: 'center' });
    const r = el.getBoundingClientRect();
    return [r.left + r.width / 2, r.top + r.height / 2];
  };
  const fire = (el, type, x, y, init = {}) => {
    const common = { bubbles: true, cancelable: true, composed: true, view: window, clientX: x, clientY: y, button: 0, ...init };
    const pointerType = type.startsWith('pointer');
    el.dispatchEvent(pointerType ? new PointerEvent(type, { ...common, pointerId: 1, pointerType: 'mouse', isPrimary: true }) : new MouseEvent(type, common));
  };
  const describe = (el) => ({ tag: el.tagName.toLowerCase(), role: roleOf(el), name: nameOf(el) });
  const click = async ({ uid, x, y, double }) => {
    let el, cx, cy, obstructedBy = null;
    if (uid !== undefined && uid !== null) {
      el = element(uid);
      [cx, cy] = center(el);
      const top = document.elementFromPoint(cx, cy);
      if (top && !el.contains(top) && !top.contains(el)) obstructedBy = describe(top);
    } else {
      cx = x; cy = y;
      el = document.elementFromPoint(cx, cy);
      if (!el) throw new Error(`nothing at ${x},${y} (viewport is ${innerWidth}x${innerHeight})`);
    }
    for (let i = 0; i < (double ? 2 : 1); i++) {
      for (const t of ['pointerover', 'mouseover', 'pointerdown', 'mousedown']) fire(el, t, cx, cy, { buttons: t.endsWith('down') ? 1 : 0 });
      if (el.focus) el.focus({ preventScroll: true });
      for (const t of ['pointerup', 'mouseup']) fire(el, t, cx, cy);
      fire(el, 'click', cx, cy, { detail: i + 1 });
    }
    if (double) fire(el, 'dblclick', cx, cy, { detail: 2 });
    await sleep(60);
    return { clicked: describe(el), obstructedBy, url: location.href };
  };
  const hover = async ({ uid, x, y }) => {
    let el, cx, cy;
    if (uid !== undefined && uid !== null) { el = element(uid); [cx, cy] = center(el); } else { cx = x; cy = y; el = document.elementFromPoint(cx, cy); }
    if (!el) throw new Error('nothing to hover');
    for (const t of ['pointerover', 'mouseover', 'pointerenter', 'mouseenter', 'pointermove', 'mousemove']) fire(el, t, cx, cy);
    await sleep(60);
    return { hovered: describe(el) };
  };
  const setValue = (el, value) => {
    const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : el instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value);
    el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  };
  const fill = async ({ uid, value }) => {
    const el = element(uid);
    el.scrollIntoView({ block: 'center' });
    el.focus({ preventScroll: true });
    value = String(value ?? '');
    if (el instanceof HTMLSelectElement) {
      const option = [...el.options].find((o) => o.value === value || o.text.trim() === value);
      if (!option) throw new Error(`no option "${value}" in ${nameOf(el)}`);
      setValue(el, option.value);
    } else if (el.type === 'checkbox' || el.type === 'radio') {
      const want = value === 'true' || value === 'on' || value === '1';
      if (el.checked !== want) el.click();
    } else if (el.isContentEditable) {
      document.execCommand('selectAll', false);
      document.execCommand('insertText', false, value);
    } else {
      setValue(el, value);
    }
    return { filled: describe(el), value: 'value' in el ? text(el.value, 120) : text(el.textContent, 120) };
  };
  const typeText = async ({ text: input, uid }) => {
    if (uid !== undefined && uid !== null) element(uid).focus({ preventScroll: true });
    const el = document.activeElement || document.body;
    if (!document.execCommand('insertText', false, input) && 'value' in el) setValue(el, el.value + input);
    return { typedInto: describe(el) };
  };
  const KEYS = { Enter: 13, Escape: 27, Tab: 9, Backspace: 8, Delete: 46, ArrowUp: 38, ArrowDown: 40, ArrowLeft: 37, ArrowRight: 39, Space: 32, ' ': 32, Home: 36, End: 35, PageUp: 33, PageDown: 34 };
  const pressKey = async ({ key, uid }) => {
    if (uid !== undefined && uid !== null) element(uid).focus({ preventScroll: true });
    const el = document.activeElement || document.body;
    const parts = String(key).split('+'), main = parts.pop();
    const mods = { ctrlKey: parts.includes('Control') || parts.includes('Ctrl'), shiftKey: parts.includes('Shift'), altKey: parts.includes('Alt'), metaKey: parts.includes('Meta') || parts.includes('Cmd') };
    const init = { key: main === 'Space' ? ' ' : main, code: main.length === 1 ? 'Key' + main.toUpperCase() : main, keyCode: KEYS[main] || main.toUpperCase().charCodeAt(0), bubbles: true, cancelable: true, composed: true, ...mods };
    const down = el.dispatchEvent(new KeyboardEvent('keydown', init));
    if (down) {
      if ((mods.metaKey || mods.ctrlKey) && main.toLowerCase() === 'a') document.execCommand('selectAll', false);
      else if (main === 'Enter') {
        el.dispatchEvent(new KeyboardEvent('keypress', init));
        if (el instanceof HTMLTextAreaElement || el.isContentEditable) document.execCommand('insertLineBreak', false);
        else if (el.form && el instanceof HTMLInputElement) el.form.requestSubmit();
        else if (el instanceof HTMLButtonElement || el instanceof HTMLAnchorElement) el.click();
      } else if (main === 'Backspace') document.execCommand('delete', false);
      else if (main === 'Tab') {
        const order = [...document.querySelectorAll(INTERACTIVE)].filter(visible);
        const next = order[(order.indexOf(el) + (mods.shiftKey ? -1 : 1) + order.length) % order.length];
        if (next) next.focus();
      } else if (main.length === 1 && !mods.metaKey && !mods.ctrlKey) document.execCommand('insertText', false, main);
    }
    el.dispatchEvent(new KeyboardEvent('keyup', init));
    await sleep(40);
    return { pressed: String(key), on: describe(el) };
  };
  const scroll = async ({ uid, dx = 0, dy = 0, to }) => {
    if (uid !== undefined && uid !== null) element(uid).scrollIntoView({ block: 'center' });
    else if (to === 'top') scrollTo(0, 0);
    else if (to === 'bottom') scrollTo(0, document.documentElement.scrollHeight);
    else scrollBy(dx, dy);
    await sleep(60);
    return { scrollX: Math.round(scrollX), scrollY: Math.round(scrollY), pageHeight: document.documentElement.scrollHeight };
  };
  const waitFor = async ({ text: needle, selector, timeout = 10000 }) => {
    const end = Date.now() + Math.min(timeout, 60000);
    for (;;) {
      if (needle && (document.body?.innerText || '').includes(needle)) return { found: 'text' };
      if (selector && document.querySelector(selector)) return { found: 'selector' };
      if (Date.now() > end) throw new Error(`timed out waiting for ${needle ? `text "${needle}"` : `selector ${selector}`}`);
      await sleep(100);
    }
  };

  // ---- what the page logged and loaded
  const consoleLog = ({ clear }) => { const out = con.slice(); if (clear) con.length = 0; return out; };
  const network = ({ clear }) => {
    const resources = performance.getEntriesByType('resource')
      .filter((e) => !['fetch', 'xmlhttprequest'].includes(e.initiatorType))
      .map((e) => ({ type: e.initiatorType, method: 'GET', url: clip(e.name, 500), status: e.responseStatus || null, ms: Math.round(e.duration) }));
    const out = [...resources, ...net];
    if (clear) { net.length = 0; performance.clearResourceTimings(); }
    return out;
  };

  // Plain data for anything an evaluated script returns: DOM nodes become descriptions, cycles are cut.
  const serialize = (value) => {
    const seen = new WeakSet();
    const out = JSON.stringify(value, (key, v) => {
      if (v === undefined) return null;
      if (typeof v === 'bigint') return String(v);
      if (typeof v === 'function') return `[function ${v.name || 'anonymous'}]`;
      if (v instanceof Node) return v.nodeType === Node.ELEMENT_NODE ? `<${v.tagName.toLowerCase()}${v.id ? '#' + v.id : ''}>` : String(v.nodeName);
      if (v instanceof Error) return { error: v.message };
      if (v && typeof v === 'object') { if (seen.has(v)) return '[circular]'; seen.add(v); }
      return v;
    });
    return out === undefined ? 'null' : out;
  };

  // Where an element is, for an engine that sends real mouse events: its centre in the viewport after scrolling
  // it into view, or what is at a given point. `obstructedBy` is set when something else covers the element.
  const locate = async ({ uid, x, y }) => {
    if (uid !== undefined && uid !== null) {
      const el = element(uid);
      const [cx, cy] = center(el);
      await sleep(30);
      const [fx, fy] = center(el);
      const top = document.elementFromPoint(fx, fy);
      return { x: fx, y: fy, clicked: describe(el), obstructedBy: top && !el.contains(top) && !top.contains(el) ? describe(top) : null };
    }
    const el = document.elementFromPoint(x, y);
    if (!el) throw new Error(`nothing at ${x},${y} (viewport is ${innerWidth}x${innerHeight})`);
    return { x, y, clicked: describe(el), obstructedBy: null };
  };
  const focusElement = async ({ uid }) => { const el = element(uid); el.focus({ preventScroll: true }); return { focused: describe(el) }; };

  const actions = { snapshot, click, hover, fill, type: typeText, press: pressKey, scroll, wait: waitFor, console: consoleLog, network, locate, focus: focusElement };
  window.__xctx = {
    serialize,
    async call(name, args) {
      const action = actions[name];
      if (!action) throw new Error(`unknown action ${name}`);
      return serialize(await action(args || {}));
    },
  };
})();
