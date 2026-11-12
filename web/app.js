// Kiteline phone app. Plain JS, no build step, no inline script (strict CSP).
'use strict';

const $ = sel => document.querySelector(sel);
const main = $('#main');
const NAMES = { claude: 'Claude', codex: 'Codex', gemini: 'Gemini', pi: 'Pi', opencode: 'OpenCode' };
const STATE_LABEL = { asking: 'Needs you', working: 'Working', open: 'Open', history: 'History' };
const STATE_RANK = { asking: 0, working: 1, open: 2, history: 3 };

const app = {
  sessions: [], v: '', filter: 'all', query: '', showHistory: false,
  view: 'list', detailId: null, detailV: '', events: null, me: null,
  approvals: [], approvalsV: '', screenTimer: null,
};

function newId() {
  if (crypto.randomUUID) return crypto.randomUUID();
  const b = crypto.getRandomValues(new Uint8Array(16));
  return [...b].map(x => x.toString(16).padStart(2, '0')).join('');
}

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

function stateOf(s) { return app.approvals.some(a => a.sessionId === s.id) ? 'asking' : s.liveState; }

function sessionItem(s) {
  const st = stateOf(s);
  return h('li', {}, h('button', { class: 'item', onclick: () => openSession(s.id) },
    h('div', { class: 'top' },
      h('span', { class: `badge ${st}`, text: STATE_LABEL[st] || st }),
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
  const list = filtered().sort((a, b) => (STATE_RANK[stateOf(a)] - STATE_RANK[stateOf(b)]) || (Date.parse(b.updatedAt) - Date.parse(a.updatedAt)));
  const live = list.filter(s => s.liveState !== 'history');
  const hist = list.filter(s => s.liveState === 'history');
  const kids = [];
  if (app.approvals.length) {
    kids.push(h('div', { class: 'section', text: `Needs you (${app.approvals.length})` }));
    kids.push(...app.approvals.map(a => approvalCard(a, true)));
  }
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
  stopScreen();
  app.view = 'detail'; app.detailId = id; app.detailV = ''; app.detailSession = null;
  if (push) history.pushState({ s: id }, '', `/?s=${encodeURIComponent(id)}`);
  const s = app.sessions.find(x => x.id === id);
  setTitle(s ? s.title : 'Session', true);
  // Built once; live updates only replace meta / messages / cards, never the composer.
  app.d = {
    meta: h('div', {}),
    cards: h('div', { id: 'cards' }),
    msgs: h('div', { class: 'msgs' }, h('p', { class: 'muted center pad', text: 'Loading…' })),
    screen: h('div', { class: 'screen', hidden: true }),
    composer: h('div', { class: 'composer', hidden: true }),
  };
  show(app.d.meta, app.d.msgs, app.d.screen, app.d.cards, app.d.composer);
  renderCards();
  await loadDetail(true);
}

async function loadDetail(first) {
  if (app.view !== 'detail') return;
  const r = await api(`/api/sessions/${encodeURIComponent(app.detailId)}?v=${encodeURIComponent(app.detailV)}`);
  if (r.status === 401 || r.status === 403) return boot();
  if (r.status === 404) { app.d.msgs.replaceChildren(h('p', { class: 'empty', text: 'This session is no longer listed.' })); return; }
  if (!r.ok || r.body.same) return;
  app.detailV = r.body.v;
  const { session: s, messages, terminal } = r.body;
  app.detailSession = s; app.terminal = terminal || { canType: false };
  setTitle(s.title, true);
  const atBottom = window.innerHeight + window.scrollY >= document.body.scrollHeight - 80;
  renderMeta();
  app.d.msgs.replaceChildren(...(messages.length ? messages.map(m => h('div', { class: `msg ${m.role}` },
    markdown(m.text), m.at ? h('time', { class: 'when', datetime: m.at, text: new Date(m.at).toLocaleString() }) : null))
    : [h('p', { class: 'empty', text: 'No messages yet.' })]));
  renderComposer();
  if (first || atBottom) window.scrollTo(0, document.body.scrollHeight);
}

function renderMeta() {
  const s = app.detailSession;
  if (!s || !app.d) return;
  const st = stateOf(s);
  app.d.meta.replaceChildren(h('p', { class: 'meta' },
    h('span', { class: `badge ${st}`, text: STATE_LABEL[st] }), ' ',
    `${NAMES[s.harness] || s.harness} · ${s.cwd}${s.currentModel ? ' · ' + s.currentModel : ''}${s.tty ? ' · ' + s.tty : ''}`));
}

// ---------- Composer: send, stop, live screen ----------
function renderComposer() {
  const c = app.d.composer;
  const t = app.terminal || {};
  const s = app.detailSession;
  c.hidden = false;
  if (!t.canType) {
    delete c.dataset.ready;
    const note = h('p', { class: 'muted small', text: s && s.liveState === 'history' ? 'Not running. Start it on the computer to send messages.' : (t.reason || 'Read-only.') });
    if (!t.takeOver) { c.replaceChildren(note); return; }
    const status = h('p', { class: 'sendstatus', role: 'status' });
    const btn = h('button', { class: 'btn secondary', type: 'button' }, 'Move to tmux');
    btn.addEventListener('click', async () => {
      if (s.liveState !== 'open') { status.className = 'sendstatus err'; status.textContent = 'Wait until the agent is idle.'; return; }
      if (!confirm('Restart this session inside tmux so the phone can type into it? The agent restarts with the same conversation; at the computer, follow it with "tmux attach".')) return;
      btn.disabled = true; status.className = 'sendstatus'; status.textContent = 'Moving…';
      const r = await api(`/api/sessions/${encodeURIComponent(app.detailId)}/takeover`, { method: 'POST', body: '{}' });
      btn.disabled = false;
      if (r.ok) { status.textContent = `Moved. At the computer: ${r.body.attach}`; app.detailV = ''; setTimeout(() => loadDetail(false), 2500); }
      else { status.className = 'sendstatus err'; status.textContent = r.body.error || `Failed (${r.status})`; }
    });
    c.replaceChildren(note, h('div', { class: 'row' }, btn), status);
    return;
  }
  if (c.dataset.ready === app.detailId) { updateComposerState(); return; }
  c.dataset.ready = app.detailId;
  const draftKey = `kl_draft_${app.detailId}`;
  let draft = '';
  try { draft = localStorage.getItem(draftKey) || ''; } catch { /* storage off */ }
  const ta = h('textarea', { id: 'msg', rows: 2, placeholder: `Message ${NAMES[s.harness] || 'the agent'}…`, 'aria-label': 'Message' });
  ta.value = draft;
  ta.addEventListener('input', () => { try { localStorage.setItem(draftKey, ta.value); } catch { /* */ } });
  const status = h('p', { class: 'sendstatus', role: 'status' });
  const send = h('button', { class: 'btn send', type: 'submit' }, 'Send');
  const stop = h('button', { class: 'btn secondary', type: 'button', id: 'stop', onclick: () => key('escape', status) }, 'Stop');
  const scr = h('button', { class: 'btn secondary', type: 'button', onclick: toggleScreen }, 'Screen');
  let pendingId = null, pendingText = null;
  const form = h('form', {
    onsubmit: async e => {
      e.preventDefault();
      const text = ta.value;
      if (!text.trim()) return;
      // Same text after a failure reuses the delivery id: the server never types it twice.
      if (text !== pendingText) { pendingId = newId(); pendingText = text; }
      send.disabled = true; status.className = 'sendstatus'; status.textContent = 'Sending…';
      let r;
      try { r = await api(`/api/sessions/${encodeURIComponent(app.detailId)}/send`, { method: 'POST', body: JSON.stringify({ text, deliveryId: pendingId }) }); }
      catch { r = { ok: false, body: { error: 'No connection. Tap Send again: it will not be sent twice.' } }; }
      send.disabled = false;
      if (r.ok) {
        status.textContent = r.body.status === 'delivered' ? 'Delivered ✓' : 'Sent (not confirmed yet)';
        ta.value = ''; pendingId = null; pendingText = null;
        try { localStorage.removeItem(draftKey); } catch { /* */ }
        setTimeout(() => loadDetail(false), 800);
      } else {
        status.className = 'sendstatus err';
        status.textContent = r.body.error || `Not sent (${r.status})`;
      }
    },
  }, ta, h('div', { class: 'row' }, stop, scr, h('span', { class: 'spacer' }), send), status);
  c.replaceChildren(form);
  updateComposerState();
}

function updateComposerState() {
  const stop = $('#stop');
  if (stop) stop.hidden = !app.detailSession || app.detailSession.liveState !== 'working';
}

async function key(k, status) {
  const r = await api(`/api/sessions/${encodeURIComponent(app.detailId)}/key`, { method: 'POST', body: JSON.stringify({ key: k }) });
  if (status) { status.className = r.ok ? 'sendstatus' : 'sendstatus err'; status.textContent = r.ok ? (k === 'escape' ? 'Stop sent' : '') : (r.body.error || 'Key not sent'); }
  if (app.screenTimer) loadScreen();
}

function stopScreen() { if (app.screenTimer) { clearInterval(app.screenTimer); app.screenTimer = null; } }

function toggleScreen() {
  const el = app.d.screen;
  if (!el.hidden) { el.hidden = true; stopScreen(); return; }
  el.hidden = false;
  el.replaceChildren(h('p', { class: 'muted small', text: 'Reading the terminal…' }));
  loadScreen();
  app.screenTimer = setInterval(() => { if (document.visibilityState === 'visible') loadScreen(); }, 1500);
}

async function loadScreen() {
  if (app.view !== 'detail') return stopScreen();
  const r = await api(`/api/sessions/${encodeURIComponent(app.detailId)}/screen`);
  const el = app.d.screen;
  if (!r.ok) { el.replaceChildren(h('p', { class: 'err', text: r.body.error || 'Cannot read the terminal.' })); return; }
  const pre = h('pre', { class: 'term', text: r.body.text });
  const keys = r.body.keys ? h('div', { class: 'keys' },
    [['↑', 'up'], ['↓', 'down'], ['Enter', 'enter'], ['Esc', 'escape'], ['1', '1'], ['2', '2'], ['3', '3'], ['Tab', 'tab']]
      .map(([label, k]) => h('button', { class: 'key', type: 'button', onclick: () => key(k) }, label)))
    : h('p', { class: 'muted small', text: `${r.body.kind}: whole messages only (no single keys).` });
  el.replaceChildren(pre, keys);
  pre.scrollTop = pre.scrollHeight;
}

// ---------- Approvals ----------
function approvalCard(a, withSession) {
  const s = app.sessions.find(x => x.id === a.sessionId);
  const status = h('p', { class: 'sendstatus', role: 'status' });
  const reason = h('input', { type: 'text', placeholder: 'Reason (optional, shown to the agent)', 'aria-label': 'Deny reason' });
  const answer = async (decision, btns) => {
    btns.forEach(b => { b.disabled = true; });
    const r = await api(`/api/approvals/${encodeURIComponent(a.id)}`, { method: 'POST', body: JSON.stringify({ decision, message: reason.value }) });
    if (r.ok) status.textContent = decision === 'allow' ? 'Allowed ✓' : 'Denied';
    else { status.className = 'sendstatus err'; status.textContent = r.body.error || `Failed (${r.status})`; }
    loadApprovals();
  };
  const allow = h('button', { class: 'btn allow', type: 'button' }, 'Allow');
  const deny = h('button', { class: 'btn danger', type: 'button' }, 'Deny');
  allow.addEventListener('click', () => answer('allow', [allow, deny]));
  deny.addEventListener('click', () => answer('deny', [allow, deny]));
  return h('section', { class: 'card approval', 'data-id': a.id },
    h('div', { class: 'top' }, h('span', { class: 'badge asking', text: 'Approve?' }), h('strong', { text: a.tool }), h('span', { class: 'spacer' }), h('span', { class: 'muted', text: ago(a.createdAt) })),
    withSession ? h('button', { class: 'linkish', type: 'button', onclick: () => openSession(a.sessionId) }, `${NAMES[a.harness] || a.harness} · ${s ? s.title : folder(a.cwd)}`) : null,
    h('pre', { class: 'cmd' }, h('code', { text: a.summary || a.tool })),
    a.detail && a.detail !== 'null' ? h('details', {}, h('summary', { text: 'Details' }), h('pre', {}, h('code', { text: a.detail }))) : null,
    a.mode && a.mode !== 'default' ? h('p', { class: 'muted small', text: `Permission mode: ${a.mode}` }) : null,
    reason, h('div', { class: 'row' }, deny, h('span', { class: 'spacer' }), allow), status);
}

function renderCards() {
  if (app.view === 'list') return renderBody();
  if (app.view !== 'detail' || !app.d) return;
  renderMeta();
  const mine = app.approvals.filter(a => a.sessionId === app.detailId);
  const have = [...app.d.cards.querySelectorAll('.approval')].map(c => c.dataset.id).join();
  if (have === mine.map(a => a.id).join()) return; // keep typed reasons
  app.d.cards.replaceChildren(...mine.map(a => approvalCard(a, false)));
  if (mine.length && app.d.cards.scrollIntoView) app.d.cards.scrollIntoView({ block: 'nearest' });
}

async function loadApprovals() {
  const r = await api('/api/approvals');
  if (!r.ok) return;
  if (r.body.v === app.approvalsV) return;
  const before = app.approvals.length;
  app.approvals = r.body.approvals || [];
  app.approvalsV = r.body.v;
  renderCards();
  if (app.approvals.length > before && navigator.vibrate) navigator.vibrate(80);
}

async function settings() {
  stopScreen();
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
      h('p', { text: ios ? 'In Safari: Share → Add to Home Screen. Notifications (coming) only work from the Home Screen app.' : 'Browser menu → Install app / Add to Home screen.' })) : null,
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
  stopScreen();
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
    loadApprovals();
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
  es.addEventListener('approvals', e => {
    app.gotEvent = true;
    if (e.data !== app.approvalsV) loadApprovals();
  });
  es.addEventListener('error', () => {
    setConn('offline');
    if (es.readyState === EventSource.CLOSED) { app.events = null; setTimeout(boot, 5000); }
  });
}

document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible' && app.me) { loadSessions(); loadApprovals(); if (app.view === 'detail') loadDetail(false); }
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
  if (!d) {
    app.me = null; app.view = 'signin';
    const code = sessionStorage.getItem('kl_pair');
    if (code && r.body.pairWithoutPassword) {
      // One-time QR/link: no password needed.
      show(h('p', { class: 'muted center pad', text: 'Signing in with the pairing code…' }));
      const a = await api('/api/auth', { method: 'POST', body: JSON.stringify({ password: '', pairCode: code }) });
      sessionStorage.removeItem('kl_pair');
      if (a.status === 200) return boot();
      return signIn(a.body.error || 'Pairing code not accepted. Sign in with the password.');
    }
    return signIn();
  }
  if (d.status !== 'approved') { app.me = null; app.view = 'pending'; return pending(d); }
  app.me = d;
  await Promise.all([loadSessions(), loadApprovals()]);
  route();
  listen();
}

if ('serviceWorker' in navigator && window.isSecureContext) navigator.serviceWorker.register('/sw.js').catch(() => {});
boot();
