// Kiteline phone app (phase 1: read-only). Plain JS, no build step, no inline script (strict CSP).
'use strict';

const $ = sel => document.querySelector(sel);
const main = $('#main');
const NAMES = { claude: 'Claude', codex: 'Codex', gemini: 'Gemini', pi: 'Pi', opencode: 'OpenCode' };
const STATE_LABEL = { asking: 'Needs you', working: 'Working', open: 'Open', history: 'History' };
const STATE_RANK = { asking: 0, working: 1, open: 2, history: 3 };

const app = {
  sessions: [], v: '', filter: 'all', query: '', showHistory: false,
  view: 'list', detailId: null, detailV: '', events: null, me: null,
};

// ---------- DOM helpers (never innerHTML with data) ----------
function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'text') el.textContent = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const kid of kids.flat()) if (kid != null && kid !== false) el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  return el;
}
function show(...nodes) { main.replaceChildren(...nodes); }
function setTitle(t, back) {
  $('#title').textContent = t;
  $('#back').hidden = !back;
  $('#menu').hidden = !app.me;
}
function setConn(text) { $('#conn').textContent = text; }

function ago(iso) {
  const s = Math.max(0, (Date.now() - Date.parse(iso)) / 1000);
  if (s < 60) return 'now';
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}
function folder(cwd) { return (cwd || '').replace(/\/+$/, '').split('/').pop() || cwd || ''; }

// ---------- Markdown-lite (builds DOM; text is never parsed as HTML) ----------
function inline(text) {
  const out = [];
  const re = /(`[^`\n]+`)|(\*\*[^*\n]+\*\*)|(\[[^\]\n]+\]\((https?:\/\/[^)\s]+)\))/g;
  let last = 0, m;
  while ((m = re.exec(text))) {
    if (m.index > last) out.push(text.slice(last, m.index));
    if (m[1]) out.push(h('code', { text: m[1].slice(1, -1) }));
    else if (m[2]) out.push(h('strong', { text: m[2].slice(2, -2) }));
    else if (m[3]) out.push(h('a', { href: m[4], target: '_blank', rel: 'noopener noreferrer', text: m[3].slice(1, m[3].indexOf('](')) }));
    last = re.lastIndex;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}
function markdown(src) {
  const frag = document.createDocumentFragment();
  const parts = src.split(/^```[^\n]*\n?/m);
  parts.forEach((part, i) => {
    if (i % 2 === 1) { frag.append(h('pre', {}, h('code', { text: part.replace(/\n$/, '') }))); return; }
    for (const block of part.split(/\n{2,}/)) {
      const lines = block.split('\n').filter(l => l.trim() !== '');
      if (!lines.length) continue;
      const head = lines[0].match(/^(#{1,6})\s+(.*)$/);
      if (head && lines.length === 1) { frag.append(h(head[1].length <= 2 ? 'h3' : 'h4', {}, inline(head[2]))); continue; }
      if (lines.every(l => /^\s*([-*]|\d+[.)])\s+/.test(l))) {
        const ordered = /^\s*\d/.test(lines[0]);
        frag.append(h(ordered ? 'ol' : 'ul', {}, lines.map(l => h('li', {}, inline(l.replace(/^\s*([-*]|\d+[.)])\s+/, ''))))));
        continue;
      }
      const p = h('p');
      lines.forEach((l, j) => { if (j) p.append(h('br')); p.append(...inline(l)); });
      frag.append(p);
    }
  });
  return frag;
}

// ---------- API ----------
async function api(path, opts = {}) {
  const res = await fetch(path, { headers: { 'content-type': 'application/json' }, ...opts });
  let body = {};
  try { body = await res.json(); } catch { /* empty body */ }
  return { status: res.status, ok: res.ok, body };
}

// ---------- Screens: auth ----------
function needSetup() {
  setTitle('Kiteline');
  show(h('section', { class: 'card' },
    h('h2', { text: 'Set a password first' }),
    h('p', {}, 'On the computer running Kiteline, run ', h('code', { text: 'kl setup' }), ', then reload this page.'),
    h('button', { class: 'btn', onclick: boot }, 'Reload')));
}

function signIn(message) {
  setTitle('Sign in');
  const pair = sessionStorage.getItem('kl_pair');
  const pw = h('input', { type: 'password', id: 'pw', autocomplete: 'current-password', required: true, minlength: 8 });
  const err = h('p', { class: 'err', role: 'alert', text: message || '' });
  const btn = h('button', { class: 'btn', type: 'submit' }, 'Sign in');
  const form = h('form', {
    class: 'card',
    onsubmit: async e => {
      e.preventDefault();
      btn.disabled = true; err.textContent = '';
      const r = await api('/api/auth', { method: 'POST', body: JSON.stringify({ password: pw.value, pairCode: sessionStorage.getItem('kl_pair') || undefined }) });
      btn.disabled = false;
      if (r.status === 200 || r.status === 202) { sessionStorage.removeItem('kl_pair'); return boot(); }
      err.textContent = r.body.error || `Sign-in failed (${r.status})`;
    },
  },
    h('h2', { text: 'Your coding agents, here' }),
    h('p', { class: 'muted', text: pair ? 'This phone will be approved automatically (pairing link).' : 'Without a pairing link, the computer must approve this phone.' }),
    h('label', { for: 'pw', text: 'Kiteline password' }), pw, err, btn);
  show(form);
  pw.focus();
}

function pending(device) {
  setTitle('Waiting for approval');
  show(h('section', { class: 'card' },
    h('h2', { text: 'Approve this phone on the computer' }),
    h('p', {}, 'Run this on the computer running Kiteline:'),
    h('pre', {}, h('code', { text: `kl devices approve ${device.id}` })),
    h('p', { class: 'muted', text: 'This page continues by itself once approved.' }),
    h('button', { class: 'btn secondary', onclick: signOut }, 'Use a different password')));
  setTimeout(async () => { if (app.view === 'pending') boot(); }, 3000);
}

async function signOut() {
  await api('/api/auth/logout', { method: 'POST', body: '{}' });
  app.me = null;
  if (app.events) { app.events.close(); app.events = null; }
  if (app.poll) { clearInterval(app.poll); app.poll = null; }
  boot();
}

// ---------- Screens: sessions ----------
function filtered() {
  const q = app.query.trim().toLowerCase();
  return app.sessions.filter(s => (app.filter === 'all' || s.harness === app.filter) &&
    (!q || [s.title, s.cwd, s.lastPrompt].some(x => (x || '').toLowerCase().includes(q))));
}

function sessionItem(s) {
  return h('li', {}, h('button', { class: 'item', onclick: () => openSession(s.id) },
    h('div', { class: 'top' },
      h('span', { class: `badge ${s.liveState}`, text: STATE_LABEL[s.liveState] || s.liveState }),
      h('span', { text: NAMES[s.harness] || s.harness }),
      h('span', { text: folder(s.cwd) }),
      h('span', { class: 'spacer' }),
      h('span', { text: ago(s.updatedAt) })),
    h('div', { class: 'name', text: s.title }),
    s.lastPrompt && s.lastPrompt !== s.title ? h('div', { class: 'sub', text: s.lastPrompt }) : null));
}

function renderList() {
  if (app.view !== 'list') return;
  setTitle('Sessions');
  const present = [...new Set(app.sessions.map(s => s.harness))];
  const chips = h('div', { class: 'chips', role: 'toolbar', 'aria-label': 'Filter by agent' },
    ['all', ...present].map(k => h('button', {
      class: 'chip', 'aria-pressed': String(app.filter === k),
      onclick: () => { app.filter = k; renderList(); },
    }, k === 'all' ? 'All' : NAMES[k] || k)));
  const search = h('input', { type: 'search', placeholder: 'Search sessions', 'aria-label': 'Search sessions', value: app.query });
  search.addEventListener('input', () => { app.query = search.value; renderBody(); });
  const body = h('div', { id: 'listbody' });
  show(present.length > 1 ? chips : '', search, body);
  renderBody();
}

function renderBody() {
  const body = $('#listbody');
  if (!body) return;
  const list = filtered().sort((a, b) => (STATE_RANK[a.liveState] - STATE_RANK[b.liveState]) || (Date.parse(b.updatedAt) - Date.parse(a.updatedAt)));
  const live = list.filter(s => s.liveState !== 'history');
  const hist = list.filter(s => s.liveState === 'history');
  const kids = [];
  kids.push(h('div', { class: 'section', text: `Running (${live.length})` }));
  kids.push(live.length ? h('ul', { class: 'list' }, live.map(sessionItem))
    : h('p', { class: 'empty', text: 'No agent is running right now. Start Claude Code or Codex on the computer.' }));
  if (hist.length) {
    kids.push(h('div', { class: 'section', text: `History (${hist.length})` }));
    const shown = app.showHistory || app.query ? hist : hist.slice(0, 8);
    kids.push(h('ul', { class: 'list' }, shown.map(sessionItem)));
    if (shown.length < hist.length) kids.push(h('button', { class: 'btn secondary', onclick: () => { app.showHistory = true; renderBody(); } }, `Show ${hist.length - shown.length} more`));
  }
  body.replaceChildren(...kids);
}

async function loadSessions() {
  const r = await api(`/api/sessions?v=${encodeURIComponent(app.v)}`);
  if (r.status === 401 || r.status === 403) return boot();
  if (!r.ok || r.body.same) return;
  app.sessions = r.body.sessions || [];
  app.v = r.body.v;
  if (app.view === 'list') renderBody();
}

async function openSession(id, push = true) {
  app.view = 'detail'; app.detailId = id; app.detailV = '';
  if (push) history.pushState({ s: id }, '', `/?s=${encodeURIComponent(id)}`);
  const s = app.sessions.find(x => x.id === id);
  setTitle(s ? s.title : 'Session', true);
  show(h('p', { class: 'muted center pad', text: 'Loading…' }));
  await loadDetail(true);
}

async function loadDetail(first) {
  if (app.view !== 'detail') return;
  const r = await api(`/api/sessions/${encodeURIComponent(app.detailId)}?v=${encodeURIComponent(app.detailV)}`);
  if (r.status === 401 || r.status === 403) return boot();
  if (r.status === 404) { show(h('p', { class: 'empty', text: 'This session is no longer listed.' })); return; }
  if (!r.ok || r.body.same) return;
  app.detailV = r.body.v;
  const { session: s, messages } = r.body;
  setTitle(s.title, true);
  const atBottom = window.innerHeight + window.scrollY >= document.body.scrollHeight - 40;
  const meta = h('p', { class: 'meta' },
    h('span', { class: `badge ${s.liveState}`, text: STATE_LABEL[s.liveState] }), ' ',
    `${NAMES[s.harness] || s.harness} · ${s.cwd}${s.currentModel ? ' · ' + s.currentModel : ''}${s.tty ? ' · ' + s.tty : ''}`);
  const msgs = h('div', { class: 'msgs' }, messages.length ? messages.map(m => h('div', { class: `msg ${m.role}` },
    markdown(m.text), m.at ? h('time', { class: 'when', datetime: m.at, text: new Date(m.at).toLocaleString() }) : null))
    : h('p', { class: 'empty', text: 'No messages yet.' }));
  const note = h('p', { class: 'muted center', text: 'Sending messages from the phone comes in the next version.' });
  show(meta, msgs, note);
  if (first || atBottom) window.scrollTo(0, document.body.scrollHeight);
}

async function settings() {
  app.view = 'settings';
  history.pushState({ settings: 1 }, '', '/?settings');
  setTitle('Settings', true);
  const r = await api('/api/devices');
  const devices = (r.body.devices || []).map(d => h('div', { class: 'dev' },
    h('div', { class: 'spacer' }, h('div', { text: `${d.name}${d.current ? ' (this phone)' : ''}` }),
      h('div', { class: 'muted', text: `${d.status} · last seen ${ago(d.lastSeenAt)} ago` }))));
  const standalone = matchMedia('(display-mode: standalone)').matches || navigator.standalone === true;
  const ios = /iPhone|iPad/.test(navigator.userAgent);
  show(
    h('section', { class: 'card' }, h('h2', { text: 'Devices' }), ...devices,
      h('p', { class: 'muted' }, 'Remove a device on the computer with ', h('code', { text: 'kl devices revoke <id>' }), '.')),
    !standalone ? h('section', { class: 'card' }, h('h2', { text: 'Add to Home Screen' }),
      h('p', { text: ios ? 'In Safari: Share → Add to Home Screen. Notifications (next version) only work from the Home Screen app.' : 'Browser menu → Install app / Add to Home screen.' })) : null,
    h('section', { class: 'card' }, h('dl', { class: 'kv' },
      h('dt', { text: 'Version' }), h('dd', { text: app.version || '' }),
      h('dt', { text: 'Connection' }), h('dd', { text: location.origin }))),
    h('button', { class: 'btn danger', onclick: signOut }, 'Sign out this phone'));
}

function back() {
  if (history.state && (history.state.s || history.state.settings)) history.back();
  else route();
}

function route() {
  const q = new URLSearchParams(location.search);
  if (q.get('s')) return openSession(q.get('s'), false);
  if (q.has('settings')) return settings();
  app.view = 'list';
  renderList();
}

// ---------- Live updates ----------
// Some tunnels (Cloudflare quick tunnels) hold back event streams. If no event arrives within
// a few seconds, fall back to polling the versioned endpoints (cheap: unchanged → {same:true}).
function startPolling() {
  if (app.poll) return;
  app.poll = setInterval(() => {
    if (document.visibilityState !== 'visible' || !app.me) return;
    loadSessions();
    if (app.view === 'detail') loadDetail(false);
  }, 3000);
}

function listen() {
  if (app.events) return;
  const es = new EventSource('/api/events');
  app.events = es;
  app.gotEvent = false;
  setTimeout(() => { if (!app.gotEvent) startPolling(); }, 6000);
  es.addEventListener('open', () => setConn(''));
  es.addEventListener('sessions', e => {
    setConn('');
    app.gotEvent = true;
    if (app.poll) { clearInterval(app.poll); app.poll = null; }
    if (e.data !== app.v) loadSessions().then(() => app.view === 'detail' && loadDetail(false));
  });
  es.addEventListener('error', () => {
    setConn('offline');
    if (es.readyState === EventSource.CLOSED) { app.events = null; setTimeout(boot, 5000); }
  });
}

document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible' && app.me) { loadSessions(); if (app.view === 'detail') loadDetail(false); }
});
window.addEventListener('popstate', () => app.me && route());
$('#back').addEventListener('click', back);
$('#menu').addEventListener('click', settings);

// ---------- Boot ----------
async function boot() {
  const m = location.hash.match(/pair=([\w-]+)/);
  if (m) { sessionStorage.setItem('kl_pair', m[1]); history.replaceState(null, '', location.pathname + location.search); }
  let r;
  try { r = await api('/api/auth/status'); } catch { setConn('offline'); setTimeout(boot, 5000); return; }
  app.version = r.body.version;
  const d = r.body.device;
  if (!r.body.passwordSet) { app.view = 'setup'; return needSetup(); }
  if (!d) { app.me = null; app.view = 'signin'; return signIn(); }
  if (d.status !== 'approved') { app.me = null; app.view = 'pending'; return pending(d); }
  app.me = d;
  await loadSessions();
  route();
  listen();
}

if ('serviceWorker' in navigator && window.isSecureContext) navigator.serviceWorker.register('/sw.js').catch(() => {});
boot();
