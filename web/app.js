// Kiteline phone app. Plain JS, no build step, no inline script or style (strict CSP).
'use strict';

const $ = sel => document.querySelector(sel);
const main = $('#main');
const bar = $('#bar');
const NAMES = { claude: 'Claude', codex: 'Codex', gemini: 'Gemini', pi: 'Pi', opencode: 'OpenCode' };
const FULL_NAMES = { claude: 'Claude Code', codex: 'Codex', gemini: 'Gemini CLI', pi: 'Pi', opencode: 'OpenCode' };
const PILL = { asking: ['needs', 'Needs you'], working: ['working', 'Working'], open: ['open', 'Open'] };
const STATE_RANK = { asking: 0, working: 1, open: 2, history: 3 };
const GUARD_MS = 400; // Allow and Deny ignore taps this long after a card appears
const STAY_MS = 1500; // an answered card stays this long, then leaves
const FADE_MS = 160; // a card or the kite slot fading out
const SEARCH_ABOVE = 8; // search and agent filters appear when more rows than this are visible
const SCREEN_MS = 1500; // the Screen view re-reads the terminal this often (the figure bar says so)
const WHEN_GAP_MS = 10 * 60000; // a time stamp only where the conversation paused this long
const OFFLINE = 'Offline, retrying';

const app = {
  sessions: [], v: '', filter: 'all', query: '', showHistory: false,
  view: null, detailId: null, detailV: '', events: null, me: null,
  approvals: [], approvalsV: '', screenTimer: null,
  list: null, listScroll: 0,
  celebrate: 0, // until when the next all-clear kite may loop (you allowed the last card)
  pairing: false, // this page signed in or waited for approval: show "paired" once it is approved
  dlv: null, // delivery line under your last message: { id, text, label, count, anchor }
  answeredIds: new Set(), // approvals answered on this phone
  answered: new Map(), // session id → app.v when answered here: not "asking" until the list is fresh
  cardsFor: null, // session whose conversation cards are kept (across a Screen visit)
};
// Approval cards on screen, by approval id: one map for the session list, one for the open conversation.
const cards = { list: new Map(), detail: new Map() };
// Unconfirmed sends per session ({ id, text }): the same text keeps its delivery id, so the server never
// types it twice, even after leaving the conversation and coming back.
const sends = new Map();

function newId() {
  if (crypto.randomUUID) return crypto.randomUUID();
  const b = crypto.getRandomValues(new Uint8Array(16));
  return [...b].map(x => x.toString(16).padStart(2, '0')).join('');
}
function reduced() { return !!(window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches); }

// ---------- DOM helpers (never innerHTML with data, never inline styles) ----------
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
const SVG_NS = 'http://www.w3.org/2000/svg';
function svg(tag, attrs, ...kids) {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs || {})) if (v != null && v !== false) el.setAttribute(k, String(v));
  for (const kid of kids.flat()) if (kid) el.append(kid);
  return el;
}
function setText(el, t) { if (el.textContent !== t) el.textContent = t; }
function show(...nodes) { main.replaceChildren(...nodes.flat().filter(Boolean)); main.scrollTop = 0; }
const desk = cmd => h('div', { class: 'desk' }, h('span', { class: 'p', text: '$ ' }), cmd);

// Drawn icons (line icons at the mockup's stroke; decorative, the button text says what it does).
function icon(viewBox, ...paths) {
  return svg('svg', { viewBox, fill: 'none', stroke: 'currentColor', 'stroke-width': 1.6, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true', focusable: 'false' }, paths);
}
const ICON = {
  chevron: () => icon('0 0 16 16', svg('path', { d: 'M6 4l4 4-4 4' })),
  screen: () => icon('0 0 24 24', svg('rect', { x: 3, y: 5, width: 18, height: 14, rx: 2 }), svg('path', { d: 'M7 10l3 2-3 2M12 15h4' })),
  up: () => icon('0 0 18 18', svg('path', { d: 'M9 14V4M4.5 8.5 9 4l4.5 4.5' })),
  down: () => icon('0 0 18 18', svg('path', { d: 'M9 4v10M4.5 9.5 9 14l4.5-4.5' })),
  plus: () => icon('0 0 16 16', svg('path', { d: 'M8 3v10M3 8h10' })),
  stop: () => svg('svg', { viewBox: '0 0 16 16', 'aria-hidden': 'true', focusable: 'false' }, svg('rect', { x: 3, y: 3, width: 10, height: 10, rx: 1.5, fill: 'currentColor' })),
};

// ---------- Header and views ----------
// Views with the brand lockup in the header; every other view has a back button instead.
const BRAND_VIEWS = ['list', 'signin', 'pending', 'paired', 'setup'];
function setView(view) {
  if (main.dataset.view === 'list' && view !== 'list') app.listScroll = main.scrollTop;
  stopScreen();
  app.view = view;
  main.dataset.view = view;
  const brand = BRAND_VIEWS.includes(view);
  $('#brand').hidden = !brand;
  $('#back').hidden = brand;
  $('#backlabel').textContent = view === 'screen' || view === 'changes' ? 'Session' : 'Sessions';
  $('#menu').hidden = view !== 'list' || !app.me;
  bar.classList.remove('ruled');
}
// The view's one scroller; the header takes a rule once it has scrolled. The conversation and the Screen
// view scroll under their own meta line, which already has a rule, so they never rule the header.
function scroller() {
  const v = main.dataset.view;
  return v === 'detail' || v === 'screen' ? null : main;
}
function updateRule() { const s = scroller(); bar.classList.toggle('ruled', !!s && s.scrollTop > 0); }
document.addEventListener('scroll', e => { if (e.target === scroller()) updateRule(); }, true);

// Restart the 160ms fade on a status text that just changed.
function fade(el) { el.classList.remove('fade'); void el.offsetWidth; el.classList.add('fade'); }
// Header text only when something is wrong.
function setConn(text) {
  const el = $('#conn');
  if (el.textContent === text) return;
  el.textContent = text;
  if (text) fade(el); else el.classList.remove('fade');
}

function ago(iso) {
  const s = Math.max(0, (Date.now() - Date.parse(iso)) / 1000);
  if (s < 60) return 'now';
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}
function askedAgo(iso) { return Date.now() - Date.parse(iso) < 60000 ? 'asked just now' : `asked ${ago(iso)} ago`; }
function clock(d) { return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }); }
// "18:29" today, "5 Nov 18:29" on another day.
function stamp(iso) {
  const d = new Date(iso);
  if (d.toDateString() === new Date().toDateString()) return clock(d);
  return `${d.toLocaleDateString([], { day: 'numeric', month: 'short' })} ${clock(d)}`;
}
function folder(cwd) { return (cwd || '').replace(/\/+$/, '').split('/').pop() || cwd || ''; }
const byCreated = (a, b) => Date.parse(a.createdAt) - Date.parse(b.createdAt);
const byUpdatedDesc = (a, b) => Date.parse(b.updatedAt) - Date.parse(a.updatedAt);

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
    if (i % 2 === 1) { frag.append(h('pre', { tabindex: '0' }, h('code', { text: part.replace(/\n$/, '') }))); return; }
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
// Never throws: no connection is { ok: false, status: 0, offline: true }, with a plain-words error.
async function api(path, opts = {}, offlineError = 'No connection. Try again.') {
  let res;
  try { res = await fetch(path, { headers: { 'content-type': 'application/json' }, ...opts }); }
  catch { return { status: 0, ok: false, offline: true, body: { error: offlineError } }; }
  let body = {};
  try { body = await res.json(); } catch { /* empty or not JSON */ }
  return { status: res.status, ok: res.ok, body };
}

// ---------- The kite (geometry from the landing's Kite.astro; decorative, never tappable) ----------
// Per size: drawn width and height, stroke, and a line long enough to tie onto the slot's hairline.
const KITES = {
  72: { w: 72, h: 102, sw: 5.5, line: 'M118 110 116 129C150 211.5 280 337 440 367' },
  96: { w: 96, h: 136, sw: 5.5, line: 'M118 110 116 129C150 209.4 280 330 440 360' },
  120: { w: 120, h: 170, sw: 4.2, line: 'M118 110 116 129C150 208.2 280 326 440 356' },
};
function kite(size, pose, confetti) {
  const k = KITES[size], sw = k.sw;
  const ink = '#1b1916';
  return svg('svg', { class: 'kite', 'data-pose': pose, viewBox: '0 0 240 340', width: k.w, height: k.h, 'aria-hidden': 'true', focusable: 'false' },
    svg('path', { d: k.line, fill: 'none', stroke: 'currentColor', 'stroke-width': sw, 'stroke-linecap': 'round' }),
    svg('g', { class: 'k-pose' }, svg('g', { class: 'k-loop' },
      svg('path', { d: 'M120 180C104 206 128 230 104 254S70 296 48 326', fill: 'none', stroke: 'currentColor', 'stroke-width': sw, 'stroke-linecap': 'round' }),
      svg('path', { class: 'k-bows', d: 'M114 210l-10-6v12zM114 210l10-6v12zM83 278l-10-6v12zM83 278l10-6v12z' }),
      svg('path', { d: 'M120 26 174 96 120 180Z', fill: '#e3952a', stroke: '#e3952a', 'stroke-width': 6, 'stroke-linejoin': 'round' }),
      svg('path', { d: 'M120 26 66 96 120 180Z', fill: '#f2a93b', stroke: '#f2a93b', 'stroke-width': 6, 'stroke-linejoin': 'round' }),
      svg('g', { class: 'f f-idle' },
        svg('ellipse', { cx: 107, cy: 96, rx: 9, ry: 12.5, fill: ink }),
        svg('ellipse', { cx: 137, cy: 96, rx: 9, ry: 12.5, fill: ink }),
        svg('path', { d: 'M113 118q8 7 16 0', fill: 'none', stroke: ink, 'stroke-width': sw, 'stroke-linecap': 'round' })),
      svg('g', { class: 'f f-allowed', fill: 'none', stroke: ink, 'stroke-width': sw, 'stroke-linecap': 'round' },
        svg('path', { d: 'M96 98q8-10 16 0M128 98q8-10 16 0' }),
        svg('path', { d: 'M108 110q12 15 24 0z', fill: ink, 'stroke-linejoin': 'round' })),
      svg('circle', { cx: 112, cy: 128, r: 3.6, fill: ink }))),
    confetti ? svg('g', { class: 'k-confetti' },
      svg('path', { class: 'c1 k-open', d: 'M44 60l6 7-6 7-6-7z' }),
      svg('path', { class: 'c2', d: 'M204 34l5 6-5 6-5-6z', fill: 'currentColor' }),
      svg('path', { class: 'c3', d: 'M212 150l6 7-6 7-6-7z', fill: '#f2a93b' }),
      svg('rect', { class: 'c4', x: 58, y: 112, width: 9, height: 4, rx: 2, fill: 'currentColor' }),
      svg('rect', { class: 'c5 k-open', x: 196, y: 96, width: 10, height: 4, rx: 2 })) : null);
}
// One loop and the confetti, once (paired screen). `ms` covers the longest animation; the class comes off
// afterwards so re-showing the element never replays it.
function playOnce(k, ms) {
  if (reduced()) return;
  k.classList.add('loop');
  setTimeout(() => k.classList.remove('loop'), ms);
}

// ---------- Screens: setup, sign-in, waiting, paired ----------
function needSetup() {
  setView('setup');
  show(h('h1', { class: 'title spaced', text: 'Set a password first' }),
    h('p', { class: 'lede', text: 'On the computer running Kiteline, run this, then reload this page:' }),
    desk('kl setup'),
    h('div', { class: 'actions' }, h('button', { class: 'btn', type: 'button', onclick: boot }, 'Reload')));
}

function signIn(message, pairWithoutPassword) {
  setView('signin');
  app.pairing = true;
  const pair = sessionStorage.getItem('kl_pair');
  const pw = h('input', { type: 'password', id: 'pw', autocomplete: 'current-password', placeholder: 'Password', required: true, minlength: 8 });
  const err = h('p', { class: 'err', role: 'alert', text: message || '' });
  const btn = h('button', { class: 'btn wide', type: 'submit' }, 'Sign in');
  const form = h('form', {
    class: 'form',
    onsubmit: async e => {
      e.preventDefault();
      btn.disabled = true; err.textContent = '';
      const r = await api('/api/auth', { method: 'POST', body: JSON.stringify({ password: pw.value, pairCode: sessionStorage.getItem('kl_pair') || undefined }) });
      btn.disabled = false;
      if (r.status === 200 || r.status === 202) { sessionStorage.removeItem('kl_pair'); return boot(); }
      err.textContent = r.body.error || `Sign-in failed (${r.status})`;
    },
  },
    h('label', { for: 'pw', text: 'Or sign in with the Kiteline password' }), pw,
    h('p', { class: 'hint', text: pair ? 'This phone will be approved automatically (pairing link).' : 'Without a pairing code, the computer must approve this phone.' }),
    err, btn);
  show(h('h1', { class: 'title spaced', text: 'Pair this phone' }),
    h('p', { class: 'lede', text: "Run this on your computer, then scan the QR code it prints with this phone's camera." }),
    desk('kl pair'),
    h('p', { class: 'cap-note', text: pairWithoutPassword ? 'The code works once, for 10 minutes. No password needed.' : 'The code works once, for 10 minutes.' }),
    form);
}

function pending(device) {
  setView('pending');
  app.pairing = true;
  show(h('h1', { class: 'title spaced', text: 'Approve this phone on your computer' }),
    h('p', { class: 'lede', text: 'Run this on the computer running Kiteline:' }),
    desk(`kl devices approve ${device.id}`),
    h('p', { class: 'waiting', text: 'This page continues by itself once approved.' }),
    h('div', { class: 'form bare' }, h('button', { class: 'btn line wide', type: 'button', onclick: e => signOut(e.target.nextElementSibling) }, 'Use a different password'), h('p', { class: 'err', role: 'alert' })));
  setTimeout(() => { if (app.view === 'pending') boot(); }, 3000);
}

// Shown once, when this page saw the phone become approved. Never on an ordinary start; it does not advance by itself.
function paired() {
  setView('paired');
  const k = kite(120, 'allowed', true);
  playOnce(k, 1100);
  show(h('section', { class: 'slot paired', 'aria-label': 'This phone is paired' }, k,
    h('div', { class: 'words' },
      h('h1', { text: 'This phone is paired' }),
      h('p', {}, 'with ', h('span', { class: 'host', text: location.host })),
      h('p', { text: 'It stays signed in until you remove it.' }))),
  h('div', { class: 'actions' }, h('button', { class: 'btn wide', type: 'button', onclick: () => route() }, 'Open sessions')));
}

// Everything this page remembers about a signed-in phone.
function forget() {
  app.list = null; app.listScroll = 0; app.query = ''; app.filter = 'all'; app.showHistory = false;
  app.dlv = null; app.d = null; app.celebrate = 0; app.cardsFor = null;
  app.answeredIds.clear(); app.answered.clear(); sends.clear();
  cards.list.clear(); cards.detail.clear();
}

async function signOut(errEl) {
  const r = await api('/api/auth/logout', { method: 'POST', body: '{}' });
  if (!r.ok && r.status !== 401 && r.status !== 403) {
    if (errEl) errEl.textContent = "Couldn't sign out. Check the connection and try again.";
    return;
  }
  await dropLocalSub(); // the server dropped it with the device; the browser must not keep it either
  app.me = null;
  if (app.events) { app.events.close(); app.events = null; }
  if (app.poll) { clearInterval(app.poll); app.poll = null; }
  forget();
  try {
    for (const k of Object.keys(localStorage)) if (k.startsWith('kl_draft_')) localStorage.removeItem(k);
  } catch { /* storage off */ }
  history.replaceState(null, '', '/');
  boot();
}

// ---------- Approval card: one builder for the session list and the conversation ----------
// Returns a controller: { el, a, update(a), decided, gone }. The element persists across data refreshes,
// so a typed reason survives and the arrival animation runs once.
function approvalCard(a, where) {
  const ctl = { id: a.id, a, born: performance.now(), decided: null, busy: false, gone: false, removed: false };
  const rid = `why-${where}-${a.id}`;
  const age = h('span');
  const reason = h('input', { class: 'field', id: rid, type: 'text', placeholder: 'Reason, if you deny (optional)', autocomplete: 'off' });
  const deny = h('button', { class: 'deny', type: 'button' }, 'Deny');
  const allow = h('button', { class: 'allow', type: 'button' }, 'Allow');
  const decide = h('div', { class: 'decide' }, deny, allow);
  const err = h('p', { class: 'err', role: 'alert' });
  const link = where === 'list'
    ? h('button', { class: 'link', type: 'button', onclick: () => openSession(ctl.a.sessionId) })
    : h('p', { class: 'say', text: `${FULL_NAMES[a.harness] || a.harness} is waiting for your answer.` });
  const hasDetail = a.detail && a.detail !== 'null';
  ctl.el = h('section', { class: 'card', 'data-id': a.id, 'aria-label': `Approval: ${a.tool}` },
    h('div', { class: 'cap' }, h('div', { class: 'top' }, h('span', { text: a.tool }), age), h('pre', { tabindex: '0' }, h('code', { text: a.summary || a.tool }))),
    h('div', { class: 'sheet' },
      link,
      hasDetail ? h('details', {}, h('summary', {}, ICON.chevron(), 'Details'), h('pre', { tabindex: '0' }, h('code', { text: a.detail }))) : null,
      a.mode && a.mode !== 'default' ? h('p', { class: 'mode', text: `Permission mode: ${a.mode}` }) : null,
      h('label', { class: 'vh', for: rid, text: 'Deny reason' }), reason,
      decide, err));

  const answer = async decision => {
    // Taps (and keyboard activation, which is a click too) in the first 400ms are ignored: a card that
    // slides in under a moving thumb must not be answered by accident.
    // The guard re-arms whenever the card moves or reappears (see rearm()).
    if (ctl.gone || ctl.busy || ctl.decided || performance.now() - ctl.born < GUARD_MS) return;
    ctl.busy = true; // a refresh that beats the answer must not take the card away
    allow.disabled = deny.disabled = true;
    err.textContent = '';
    const r = await api(`/api/approvals/${encodeURIComponent(a.id)}`, { method: 'POST', body: JSON.stringify({ decision, message: reason.value }) });
    if (!r.ok) {
      ctl.busy = false;
      allow.disabled = deny.disabled = false;
      err.textContent = r.body.error || `Failed (${r.status})`;
      return;
    }
    ctl.decided = decision;
    ctl.busy = false;
    app.answeredIds.add(a.id);
    app.answered.set(a.sessionId, app.v);
    reason.disabled = true;
    // Same height as the buttons, so nothing moves. A live region gets its text after it is in the page.
    const status = h('div', { class: 'decide decided', role: 'status', tabindex: '-1' });
    decide.replaceWith(status);
    status.focus({ preventScroll: true });
    setTimeout(() => {
      status.append(...(decision === 'allow' ? ['Allowed ', h('span', { class: 'tick', text: '✓' })] : ['Denied']));
      fade(status);
    }, 50);
    setTimeout(() => leaveCard(ctl, where), STAY_MS);
    loadApprovals();
  };
  allow.addEventListener('click', () => answer('allow'));
  deny.addEventListener('click', () => answer('deny'));

  ctl.update = next => {
    ctl.a = next;
    setText(age, askedAgo(next.createdAt));
    if (where === 'list') {
      const s = app.sessions.find(x => x.id === next.sessionId);
      setText(link, `${NAMES[next.harness] || next.harness} · ${s ? s.title : folder(next.cwd)}`);
    }
  };
  ctl.update(a);
  return ctl;
}

// Taps count again only 400ms after a card moved, came back into view or appeared.
function rearm(map) { const now = performance.now(); for (const c of map.values()) if (!c.gone) c.born = now; }

function arrive(el) {
  if (reduced()) return;
  el.classList.add('arriving');
  const done = () => el.classList.remove('arriving');
  el.addEventListener('animationend', e => { if (e.target === el) done(); });
  setTimeout(done, 400);
}

// Fade a card out (160ms, opacity) and remove it. A timer finishes the job even if no transitionend comes.
function leaveCard(ctl, where) {
  if (ctl.gone) return;
  ctl.gone = true;
  const el = ctl.el;
  const finish = () => {
    if (ctl.removed) return;
    ctl.removed = true;
    el.remove();
    if (cards[where].get(ctl.id) === ctl) cards[where].delete(ctl.id);
    rearm(cards[where]); // the cards below just moved up
    if (where === 'list') {
      // The kite loops once only when the last card on the list left because you allowed it here. The wish is
      // kept until the all-clear slot is actually built (the session list may still be catching up), for 5 s.
      const more = [...cards.list.values()].some(c => !c.gone);
      if (!more) app.celebrate = app.view === 'list' && ctl.decided === 'allow' ? Date.now() + 5000 : 0;
      if (!rendering) renderList();
    }
  };
  if (reduced() || !el.isConnected) { finish(); return; }
  el.classList.add('leaving');
  el.addEventListener('transitionend', e => { if (e.target === el) finish(); });
  setTimeout(finish, FADE_MS + 40);
}

// Keyed: existing card elements stay; new ones are inserted oldest first; cards answered at the desk fade out.
// A card answered here is left alone until its own timer removes it; one answered in the other place goes.
// Returns the new cards.
function syncCards(box, approvals, where) {
  const map = cards[where];
  const list = approvals.filter(a => !app.answeredIds.has(a.id) || (map.get(a.id) && map.get(a.id).decided));
  const want = new Set(list.map(a => a.id));
  for (const ctl of [...map.values()]) if (!want.has(ctl.id) && !ctl.decided && !ctl.busy) leaveCard(ctl, where);
  const added = [];
  for (const a of [...list].sort(byCreated)) {
    const have = map.get(a.id);
    if (have) { if (!have.gone) have.update(a); continue; }
    const ctl = approvalCard(a, where);
    map.set(a.id, ctl);
    const later = [...map.values()].filter(c => c !== ctl && c.el.parentNode === box && byCreated(c.a, a) > 0).sort((x, y) => byCreated(x.a, y.a))[0];
    box.insertBefore(ctl.el, later ? later.el : null);
    ctl.born = performance.now();
    arrive(ctl.el);
    added.push(ctl);
  }
  return added;
}

// ---------- Screens: session list ----------
// A session you just answered here is not "asking" any more, even while the session list is still the old one.
function liveOf(s) { return s.liveState === 'asking' && app.answered.get(s.id) === app.v ? 'working' : s.liveState; }
function stateOf(s) { return app.approvals.some(a => a.sessionId === s.id && !app.answeredIds.has(a.id)) ? 'asking' : liveOf(s); }

const rowParts = new WeakMap();
function rowEl(s, kind) {
  const id = s.id;
  const p = { name: h('span', { class: 'name' }), agent: h('span'), dir: h('span', { class: 'm' }), pill: kind === 'hist' ? null : h('span', { class: 'pill' }), time: h('time') };
  const li = h('li', { 'data-id': id }, h('button', { class: 'row', type: 'button', onclick: () => (kind === 'ask' ? openScreen(id, true, true) : openSession(id)) },
    p.name, h('span', { class: 'sub' }, p.agent, p.dir), h('span', { class: 'side' }, p.pill, p.time),
    kind === 'ask' ? h('span', { class: 'act', text: 'Open screen' }) : null));
  rowParts.set(li, p);
  return li;
}
function updateRow(li, s, kind) {
  const p = rowParts.get(li);
  setText(p.name, s.title || folder(s.cwd));
  setText(p.agent, NAMES[s.harness] || s.harness);
  setText(p.dir, folder(s.cwd));
  if (p.pill) {
    const [cls, label] = PILL[kind === 'ask' ? 'asking' : liveOf(s)] || PILL.open;
    p.pill.className = `pill ${cls}`;
    setText(p.pill, label);
  }
  p.time.setAttribute('datetime', s.updatedAt);
  setText(p.time, ago(s.updatedAt));
}
// Keyed rows: an existing row is updated and moved, never rebuilt.
function syncRows(ul, list, kind) {
  const have = new Map([...ul.children].map(li => [li.dataset.id, li]));
  list.forEach((s, i) => {
    let li = have.get(s.id);
    if (li) have.delete(s.id); else li = rowEl(s, kind);
    updateRow(li, s, kind);
    if (ul.children[i] !== li) ul.insertBefore(li, ul.children[i] || null);
  });
  for (const li of have.values()) li.remove();
}

// The list's nodes are built once per sign-in and updated in place on every data pass.
function listNodes() {
  if (app.list) return app.list;
  const L = {};
  L.h1 = h('h1', { class: 'vh', text: 'Sessions' });
  L.newRow = h('div', { class: 'newrow' }, h('button', { class: 'btn line', type: 'button', id: 'new', onclick: () => newSession() }, ICON.plus(), 'New session'));
  L.search = h('input', { class: 'field', type: 'search', placeholder: 'Search sessions', 'aria-label': 'Search sessions', autocomplete: 'off' });
  L.search.addEventListener('input', () => { app.query = L.search.value; renderList(); });
  L.chips = h('div', { class: 'chips', role: 'toolbar', 'aria-label': 'Filter by agent' });
  L.tools = h('div', { class: 'tools', hidden: true }, L.search, L.chips);
  L.needsN = h('span', { class: 'n' });
  L.needsHead = h('div', { class: 'head' }, 'Needs you', L.needsN);
  L.cards = h('div', { class: 'cards' });
  L.askRows = h('ul', { class: 'rows' });
  L.area = h('div', { class: 'needs-area' }, L.needsHead, L.cards, L.askRows);
  L.runN = h('span', { class: 'n' });
  L.runHead = h('div', { class: 'head' }, 'Running', L.runN);
  L.runRows = h('ul', { class: 'rows' });
  L.older = h('button', { class: 'older', type: 'button', onclick: showOlder });
  L.histN = h('span', { class: 'n' });
  L.histHead = h('div', { class: 'head' }, 'History', L.histN);
  L.histRows = h('ul', { class: 'rows' });
  L.nomatch = h('p', { class: 'nomatch muted', text: 'No sessions match.' });
  L.slot = null; L.slotKind = null; L.chipsKey = null;
  L.nodes = [L.h1, L.newRow, L.tools, L.area, L.runHead, L.runRows, L.older, L.histHead, L.histRows, L.nomatch];
  app.list = L;
  return L;
}

function showOlder() {
  app.showHistory = true;
  renderList();
  const first = app.list.histRows.querySelector('button');
  if (first) first.focus();
}

function syncChips(L) {
  const present = [...new Set(app.sessions.map(s => s.harness))];
  if (app.filter !== 'all' && !present.includes(app.filter)) app.filter = 'all';
  const keys = present.length > 1 ? ['all', ...present] : [];
  if (L.chipsKey !== keys.join()) {
    L.chipsKey = keys.join();
    L.chips.replaceChildren(...keys.map(k => h('button', {
      class: 'chip', type: 'button', 'data-k': k, onclick: () => { app.filter = k; renderList(); },
    }, k === 'all' ? 'All' : NAMES[k] || k)));
  }
  for (const b of L.chips.children) b.setAttribute('aria-pressed', String(b.dataset.k === app.filter));
  L.chips.hidden = !keys.length;
}

// The kite slot holds the Needs-you place when nothing needs you.
function slotEl(kind) {
  const count = h('p');
  let k;
  if (kind === 'clear') {
    // After you allow the last card: the kite arrives in the allowed pose and loops once (700ms). 100ms in, the
    // pose starts its 600ms settle to idle, so both end at 700ms; the allowed face holds until then and
    // crossfades to idle in 160ms. Still after 860ms. Reduced motion: idle and still.
    const cheer = app.celebrate > Date.now() && !reduced();
    app.celebrate = 0;
    k = kite(72, cheer ? 'allowed' : 'idle');
    if (cheer) {
      k.classList.add('cheer', 'loop');
      setTimeout(() => k.setAttribute('data-pose', 'idle'), 100);
      setTimeout(() => k.classList.remove('cheer', 'loop'), 700);
    }
  } else {
    k = kite(96, 'idle');
  }
  const title = kind === 'clear' ? 'Nothing needs you' : 'No agent is running';
  const wrap = h('div', { class: 'slotwrap' },
    h('section', { class: `slot ${kind}`, 'aria-label': title }, k, h('div', { class: 'words' }, h('h2', { text: title }), count)),
    kind === 'empty' ? desk('claude') : null);
  return { wrap, count };
}

function setSlot(L, kind, live, entering) {
  if (L.slotKind !== kind) {
    const old = L.slot;
    if (old) {
      // A card arrived while you watch: the kite fades out underneath while the card takes its place in the flow.
      if (!kind && !entering && !reduced()) { old.wrap.classList.add('leaving'); setTimeout(() => old.wrap.remove(), FADE_MS + 40); }
      else old.wrap.remove();
    }
    L.slot = kind ? slotEl(kind) : null;
    L.slotKind = kind;
    if (L.slot) L.area.prepend(L.slot.wrap);
  }
  if (!L.slot) return;
  setText(L.slot.count, kind === 'clear'
    ? `${live} agent${live === 1 ? '' : 's'} running`
    : 'Start Claude Code or Codex on your computer. It shows up here by itself.');
}

let rendering = false; // a card removed during a render must not start a second render inside it
function renderList() {
  if (app.view !== 'list' || !app.me) return;
  rendering = true;
  try { drawList(); } finally { rendering = false; }
}
function drawList() {
  const L = listNodes();
  const entering = main.firstChild !== L.h1;
  if (entering) {
    // Drop cards answered elsewhere while still detached, so they never flash back with live buttons.
    syncCards(L.cards, app.approvals, 'list');
    main.replaceChildren(...L.nodes);
    rearm(cards.list);
  }

  // Needs you: cards (oldest first), then asking sessions without a card. An asking session shows once.
  syncCards(L.cards, app.approvals, 'list');
  const carded = new Set([...app.approvals.filter(a => !app.answeredIds.has(a.id)).map(a => a.sessionId), ...[...cards.list.values()].map(c => c.a.sessionId)]);
  const live = app.sessions.filter(s => s.liveState !== 'history');
  const asking = live.filter(s => liveOf(s) === 'asking' && !carded.has(s.id)).sort((a, b) => -byUpdatedDesc(a, b));
  syncRows(L.askRows, asking, 'ask');
  L.askRows.hidden = !asking.length;
  const needs = L.cards.childElementCount + asking.length;
  L.needsHead.hidden = !needs;
  setText(L.needsN, String(needs));
  setSlot(L, needs ? null : live.length ? 'clear' : 'empty', live.length, entering);

  // Search and agent filters only when more than 8 rows are visible (or while they are in use).
  const shownAbove = new Set([...carded, ...asking.map(s => s.id)]);
  const running = live.filter(s => !shownAbove.has(s.id));
  const history = app.sessions.filter(s => s.liveState === 'history');
  const rowsVisible = asking.length + running.length + (app.showHistory ? history.length : 0);
  const tools = rowsVisible > SEARCH_ABOVE || !!app.query.trim() || app.filter !== 'all' || document.activeElement === L.search;
  L.tools.hidden = !tools;
  if (tools) syncChips(L);

  // Running, then history.
  const q = app.query.trim().toLowerCase();
  const filtering = !!q || app.filter !== 'all';
  const match = s => (app.filter === 'all' || s.harness === app.filter) &&
    (!q || [s.title, s.cwd, s.lastPrompt].some(x => (x || '').toLowerCase().includes(q)));
  const run = running.filter(match).sort((a, b) => (STATE_RANK[liveOf(a)] - STATE_RANK[liveOf(b)]) || byUpdatedDesc(a, b));
  L.runHead.hidden = L.runRows.hidden = !run.length;
  setText(L.runN, String(run.length));
  syncRows(L.runRows, run, 'run');

  const hist = history.filter(match).sort(byUpdatedDesc);
  const open = app.showHistory || !!q;
  L.older.hidden = open || !hist.length;
  setText(L.older, `Show ${hist.length} older`);
  L.histHead.hidden = L.histRows.hidden = !open || !hist.length;
  setText(L.histN, String(hist.length));
  syncRows(L.histRows, open ? hist : [], 'hist');
  L.nomatch.hidden = !(filtering && !run.length && !hist.length);

  if (entering) { main.scrollTop = app.listScroll; updateRule(); }
}

async function loadSessions() {
  const r = await api(`/api/sessions?v=${encodeURIComponent(app.v)}`);
  if (r.status === 401 || r.status === 403) return boot();
  if (!r.ok || r.body.same) return;
  app.sessions = r.body.sessions || [];
  app.v = r.body.v;
  for (const [id, v] of app.answered) if (v !== app.v) app.answered.delete(id); // fresh data says the rest
  if (app.view === 'list') renderList();
  else if (app.view === 'screen') renderScreenMeta();
}

// ---------- Meta line: state, agent, and where it runs (mono) ----------
function metaline(el, s, withTty) {
  const st = stateOf(s);
  const lead = st === 'history' ? h('span', { text: 'Not running' }) : h('span', { class: `pill ${(PILL[st] || PILL.open)[0]}`, text: (PILL[st] || PILL.open)[1] });
  el.replaceChildren(lead, h('span', { text: NAMES[s.harness] || s.harness }),
    h('span', { class: 'm', text: [folder(s.cwd), s.currentModel, withTty ? s.tty : ''].filter(Boolean).join(' · ') }));
}

// ---------- Screens: conversation ----------
async function openSession(id, push = true) {
  if (push) history.pushState({ s: id }, '', `/?s=${encodeURIComponent(id)}`);
  setView('detail');
  closeNotes(id);
  app.detailId = id; app.detailV = ''; app.terminal = null;
  app.detailSession = app.sessions.find(x => x.id === id) || null;
  // The same conversation again (e.g. back from its Screen view) keeps its cards and anything typed in them.
  if (app.cardsFor !== id) { cards.detail.clear(); app.cardsFor = id; }
  // Built once; live updates replace the meta line, the log and the cards, never a composer being typed in.
  const d = app.d = {
    title: h('h1', { class: 'otitle', text: app.detailSession ? app.detailSession.title : 'Session' }),
    meta: h('div', { class: 'metaline' }),
    log: h('div', { class: 'log' }),
    cards: h('div', { class: 'cards' }),
    composer: h('div', { class: 'composer', hidden: true }),
    messages: null,
  };
  d.fill = h('div', { class: 'fill' }, d.log, d.cards);
  d.cards.append(...[...cards.detail.values()].filter(c => !c.removed).sort((x, y) => byCreated(x.a, y.a)).map(c => c.el));
  show(d.title, d.meta, sessionTabs(id, 'conversation'), d.fill, d.composer);
  rearm(cards.detail);
  renderMeta();
  renderCards();
  await loadDetail(true);
}

async function loadDetail(first) {
  if (app.view !== 'detail') return;
  const id = app.detailId;
  const r = await api(`/api/sessions/${encodeURIComponent(id)}?v=${encodeURIComponent(app.detailV)}`);
  if (app.view !== 'detail' || app.detailId !== id) return;
  if (r.status === 401 || r.status === 403) return boot();
  const d = app.d;
  if (r.status === 404) { d.log.replaceChildren(h('p', { class: 'muted', text: 'This session is no longer listed.' })); d.composer.hidden = true; return; }
  if (!r.ok || r.body.same) return;
  app.detailV = r.body.v;
  const { session: s, messages, terminal } = r.body;
  app.detailSession = s; app.terminal = terminal || { canType: false };
  setText(d.title, s.title);
  const f = d.fill;
  const atBottom = f.scrollTop + f.clientHeight >= f.scrollHeight - 80;
  renderMeta();
  renderLog(messages);
  renderComposer();
  if (first || atBottom) f.scrollTop = f.scrollHeight;
}

function renderMeta() {
  if (app.detailSession && app.d) metaline(app.d.meta, app.detailSession, true);
}

// The text as the server shows it (kl-parsers display_text): CRLF → LF, no trailing spaces or tabs on a line,
// at most one blank line in a row, trimmed.
const norm = t => t.replace(/\r\n?/g, '\n').replace(/[ \t]+$/gm, '').replace(/\n{3,}/g, '\n\n').trim();
const sameText = (a, b) => norm(a) === norm(b);

// Where the message sent from here belongs: after the message that was last when you sent it.
function sendBase(messages, dl) {
  const a = dl.anchor;
  if (a) for (let i = messages.length - 1; i >= 0; i--) if (messages[i].role === a.role && messages[i].at === a.at && messages[i].text === a.text) return i + 1;
  return Math.min(dl.count, messages.length);
}

// Agent text is a document; your messages sit in a raised block. A time stamp only before the first
// message and after a pause of 10 minutes. The delivery line goes under your sent message once the
// transcript has it; until then under a local copy of it, in the place it was sent. Once the transcript has
// a newer message of yours, the local copy goes.
function renderLog(messages) {
  const d = app.d;
  d.messages = messages;
  const dl = app.dlv && app.dlv.id === app.detailId ? app.dlv : null;
  let at = -1, newer = false, base = messages.length;
  if (dl) {
    base = sendBase(messages, dl);
    for (let i = base; i < messages.length; i++) {
      if (messages[i].role !== 'user') continue;
      newer = true;
      if (at < 0 && sameText(messages[i].text, dl.text)) at = i;
    }
  }
  const local = dl && !newer ? msgEl({ role: 'user', text: dl.text }, dl.label) : null;
  const kids = [];
  let prev = null;
  messages.forEach((m, i) => {
    if (local && i === base) kids.push(local);
    const t = m.at ? Date.parse(m.at) : NaN;
    if (!Number.isNaN(t)) {
      if (prev === null || t - prev >= WHEN_GAP_MS) kids.push(h('p', { class: 'when', text: stamp(m.at) }));
      prev = t;
    }
    kids.push(msgEl(m, i === at ? dl.label : null));
  });
  if (local && base >= messages.length) kids.push(local);
  if (!kids.length) kids.push(h('p', { class: 'muted', text: 'No messages yet.' }));
  d.log.replaceChildren(...kids);
}

function msgEl(m, delivery) {
  if (m.role !== 'user') return h('div', { class: 'msg' }, markdown(m.text));
  let line = null;
  if (delivery) {
    line = h('p', { class: 'dlv', role: 'status' });
    if (app.d.shownDlv === delivery) line.textContent = delivery;
    else {
      // A new status: the live region goes in empty and gets its text a moment later, so it is announced.
      app.d.shownDlv = delivery;
      setTimeout(() => { line.textContent = delivery; fade(line); }, 50);
    }
  }
  return h('div', { class: 'msg you' }, h('div', { class: 'body' }, markdown(m.text)), line);
}

// ---------- Composer: send, stop, Screen ----------
function renderComposer() {
  const c = app.d.composer;
  const t = app.terminal || {};
  const s = app.detailSession;
  c.hidden = false;
  if (!t.canType) {
    delete c.dataset.ready;
    const note = h('p', { class: 'note', text: s && s.liveState === 'history' ? 'Not running. Start it on the computer to send messages.' : (t.reason || 'Read-only.') });
    if (!t.takeOver) { c.replaceChildren(note); return; }
    const status = h('p', { class: 'status', role: 'status' });
    const btn = h('button', { class: 'btn line', type: 'button' }, 'Move to tmux');
    btn.addEventListener('click', async () => {
      if (s.liveState !== 'open') { status.className = 'status err'; status.textContent = 'Wait until the agent is idle.'; return; }
      if (!confirm('Restart this session inside tmux so the phone can type into it? The agent restarts with the same conversation; at the computer, follow it with "tmux attach".')) return;
      btn.disabled = true; status.className = 'status'; status.textContent = 'Moving…';
      const r = await api(`/api/sessions/${encodeURIComponent(app.detailId)}/takeover`, { method: 'POST', body: '{}' });
      btn.disabled = false;
      if (r.ok) {
        status.textContent = `Moved. At the computer: ${r.body.attach}${r.body.note ? ` ${r.body.note}` : ''}`;
        if (r.body.note) alert(r.body.note); // the status line goes when the composer replaces it
        app.detailV = ''; setTimeout(() => loadDetail(false), 2500);
      }
      else { status.className = 'status err'; status.textContent = r.body.error || `Failed (${r.status})`; }
    });
    c.replaceChildren(note, h('div', { class: 'acts' }, btn), status);
    return;
  }
  if (c.dataset.ready === app.detailId) { updateComposerState(); return; }
  c.dataset.ready = app.detailId;
  const id = app.detailId;
  const draftKey = `kl_draft_${id}`;
  let draft = '';
  try { draft = localStorage.getItem(draftKey) || ''; } catch { /* storage off */ }
  const ta = h('textarea', { id: 'msg', rows: 1, placeholder: `Message ${NAMES[s.harness] || 'the agent'}…` });
  ta.value = draft;
  // One line, growing to five, then it scrolls (the cap is in the CSS max-height).
  const grow = () => { ta.style.height = 'auto'; ta.style.height = `${ta.scrollHeight + 2}px`; };
  const err = h('p', { class: 'err', role: 'alert' });
  // Why a new session's first message did not go in: shown until it is edited or sent.
  err.textContent = startNote(id);
  ta.addEventListener('input', () => {
    grow();
    try { localStorage.setItem(draftKey, ta.value); } catch { /* */ }
    if (startNote(id)) { setStartNote(id, ''); err.textContent = ''; }
  });
  const send = h('button', { class: 'btn', type: 'submit' }, 'Send');
  const stop = h('button', { class: 'btn line', type: 'button', id: 'stop' }, ICON.stop(), 'Stop');
  stop.addEventListener('click', async () => {
    err.textContent = '';
    const r = await key('escape');
    if (!r.ok) err.textContent = r.body.error || 'Stop not sent';
  });
  const scr = h('button', { class: 'textbtn', type: 'button', onclick: () => openScreen(id) }, ICON.screen(), 'Screen');
  let sending = false;
  const form = h('form', {
    onsubmit: async e => {
      e.preventDefault();
      const text = ta.value;
      if (!text.trim() || sending) return;
      // Same text after a failure reuses the delivery id: the server never types it twice.
      let pend = sends.get(id);
      if (!pend || pend.text !== text) { pend = { id: newId(), text }; sends.set(id, pend); }
      sending = true; send.disabled = true; err.textContent = '';
      const ms = app.d.messages || [];
      app.dlv = { id, text, label: 'Sending…', count: ms.length, anchor: ms[ms.length - 1] || null };
      renderLog(ms);
      app.d.fill.scrollTop = app.d.fill.scrollHeight;
      const r = await api(`/api/sessions/${encodeURIComponent(id)}/send`, { method: 'POST', body: JSON.stringify({ text, deliveryId: pend.id }) },
        'No connection. Tap Send again: it will not be sent twice.');
      sending = false; send.disabled = false;
      const here = app.view === 'detail' && app.detailId === id && app.d && app.d.composer === c;
      if (r.ok) {
        app.dlv = { ...app.dlv, label: r.body.status === 'delivered' ? `Delivered ✓ ${clock(new Date())}` : 'Sent (not confirmed yet)' };
        if (sends.get(id) === pend) sends.delete(id);
        setStartNote(id, '');
        // Anything typed while it was sending stays.
        try {
          if (ta.value === text) { ta.value = ''; localStorage.removeItem(draftKey); } else localStorage.setItem(draftKey, ta.value);
        } catch { /* storage off */ }
        grow();
        if (here) { renderLog(app.d.messages || []); setTimeout(() => loadDetail(false), 800); }
      } else {
        app.dlv = null;
        if (here) renderLog(app.d.messages || []);
        err.textContent = r.body.error || `Not sent (${r.status})`;
      }
    },
  }, err, h('label', { class: 'vh', for: 'msg', text: 'Message' }), ta,
  h('div', { class: 'acts' }, scr, h('span', { class: 'spacer' }), stop, send));
  c.replaceChildren(form);
  if (draft) requestAnimationFrame(grow);
  updateComposerState();
}

function updateComposerState() {
  const stop = $('#stop');
  if (stop) stop.hidden = !app.detailSession || stateOf(app.detailSession) !== 'working';
}

async function key(k) {
  return api(`/api/sessions/${encodeURIComponent(app.detailId)}/key`, { method: 'POST', body: JSON.stringify({ key: k }) });
}

// ---------- Screens: Screen (terminal and keys) ----------
const KEYS = [['1', '1'], ['2', '2'], ['3', '3'], ['up', 'up', 'Up'], ['Esc', 'escape'], ['Tab', 'tab'], ['Enter', 'enter'], ['down', 'down', 'Down']];

// From the list ("Open screen") the conversation goes into history first, so Back returns to it.
function openScreen(id, push = true, fromList = false) {
  if (push) {
    if (fromList) history.pushState({ s: id }, '', `/?s=${encodeURIComponent(id)}`);
    history.pushState({ s: id, screen: 1 }, '', `/?s=${encodeURIComponent(id)}&screen`);
  }
  setView('screen');
  app.detailId = id;
  const s = app.sessions.find(x => x.id === id);
  const sc = app.scr = {
    title: h('h1', { class: 'otitle', text: s ? s.title : 'Session' }),
    meta: h('div', { class: 'metaline' }),
    kind: h('span', { text: 'terminal' }),
    code: h('code'),
    err: h('p', { class: 'err', role: 'alert' }),
    foot: h('div', { class: 'foot' }),
    keysFor: null, loaded: false,
  };
  sc.term = h('pre', { class: 'term', 'aria-label': 'Terminal screen', tabindex: '0' }, sc.code);
  show(sc.title, sc.meta, h('div', { class: 'figbar' }, sc.kind, h('span', { text: 'updates every 1.5 s' })), sc.err, sc.term, sc.foot);
  renderScreenMeta();
  loadScreen();
  app.screenTimer = setInterval(() => { if (document.visibilityState === 'visible') loadScreen(); }, SCREEN_MS);
}

function renderScreenMeta() {
  const s = app.sessions.find(x => x.id === app.detailId);
  if (!s || !app.scr) return;
  setText(app.scr.title, s.title);
  metaline(app.scr.meta, s, false);
}

function stopScreen() { if (app.screenTimer) { clearInterval(app.screenTimer); app.screenTimer = null; } }

async function loadScreen() {
  if (app.view !== 'screen') return stopScreen();
  const id = app.detailId, sc = app.scr;
  const r = await api(`/api/sessions/${encodeURIComponent(id)}/screen`, {}, 'No connection. Retrying.');
  if (app.view !== 'screen' || app.scr !== sc) return;
  if (!r.ok) {
    if (!sc.loaded) { sc.term.hidden = true; sc.foot.hidden = true; }
    setText(sc.err, r.body.error || 'Cannot read the terminal.');
    return;
  }
  setText(sc.err, '');
  sc.term.hidden = false; sc.foot.hidden = false;
  setText(sc.kind, `terminal · ${r.body.kind}`);
  // Pinned to the last line unless you scrolled up to read. (The key block goes in first: it changes the height.)
  const t = sc.term;
  const stick = !sc.loaded || t.scrollTop + t.clientHeight >= t.scrollHeight - 8;
  const want = r.body.keys ? 'keys' : `none:${r.body.kind}`;
  if (sc.keysFor !== want) {
    sc.keysFor = want;
    sc.foot.replaceChildren(r.body.keys
      ? h('div', { class: 'keys', role: 'group', 'aria-label': 'Keys' }, KEYS.map(([label, k, name]) => h('button', {
        class: 'key', type: 'button', 'aria-label': name,
        onclick: async () => {
          const res = await key(k);
          if (res.ok) loadScreen(); else setText(sc.err, res.body.error || 'Key not sent');
        },
      }, label === 'up' ? ICON.up() : label === 'down' ? ICON.down() : label)))
      : h('p', { class: 'nokeys', text: `${r.body.kind}: whole messages only (no single keys).` }));
  }
  setText(sc.code, r.body.text || '');
  sc.loaded = true;
  if (stick) t.scrollTop = t.scrollHeight;
}

// ---------- Approvals ----------
function renderCards() {
  if (app.view === 'list') return renderList();
  if (app.view === 'screen') return renderScreenMeta();
  if (app.view !== 'detail' || !app.d) return;
  renderMeta();
  updateComposerState();
  const added = syncCards(app.d.cards, app.approvals.filter(a => a.sessionId === app.detailId), 'detail');
  if (added.length) {
    const el = added[added.length - 1].el;
    if (el.scrollIntoView) el.scrollIntoView({ block: 'nearest' });
  }
}

async function loadApprovals() {
  const r = await api('/api/approvals');
  if (!r.ok) return;
  if (r.body.v === app.approvalsV) return;
  const before = app.approvals.length;
  app.approvals = r.body.approvals || [];
  app.approvalsV = r.body.v;
  renderCards();
  // Chrome refuses (and logs) vibration before the first tap on the page.
  if (app.approvals.length > before && navigator.vibrate && navigator.userActivation && navigator.userActivation.hasBeenActive) navigator.vibrate(80);
}

// ---------- Notifications (Web Push) ----------
const PUSH_PRIVACY = "Notifications travel through your browser's push service (Google, Apple or Mozilla), encrypted: it can see when one arrives, not what it says. They show the agent and the session title, which is the start of your first message.";
const TARGET_CACHE = 'kl-open'; // sw.js keeps a tapped notification's session here for a page that was frozen
const TARGET_KEY = '/__kl/open';

function isIOS() {
  const ua = navigator.userAgent;
  // iPadOS asks for the desktop site and says "Macintosh": a Mac has no touch screen.
  return /iPhone|iPad|iPod/.test(ua) || ((/Macintosh/.test(ua) || 'standalone' in navigator) && navigator.maxTouchPoints > 1);
}
function standalone() { return matchMedia('(display-mode: standalone)').matches || navigator.standalone === true; }
// How lasting this address is: a subscription belongs to the page's origin.
function originKind(host = location.hostname) {
  if (host.endsWith('.trycloudflare.com')) return 'quick-tunnel';
  if (host.endsWith('.ts.net')) return 'tailscale';
  if (host === 'localhost' || host === '127.0.0.1' || host === '[::1]') return 'localhost';
  if (/^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(host) || host.endsWith('.local')) return 'lan';
  return 'other';
}
function keyBytes(b64) {
  const s = atob(b64.replace(/-/g, '+').replace(/_/g, '/') + '==='.slice((b64.length + 3) % 4));
  return Uint8Array.from(s, c => c.charCodeAt(0));
}
function b64url(buf) { return btoa(String.fromCharCode(...new Uint8Array(buf))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, ''); }
// The server's endpointHash: the first 8 bytes of SHA-256, hex (the endpoint itself never comes back).
async function endpointHash(endpoint) {
  const d = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(endpoint));
  return [...new Uint8Array(d).slice(0, 8)].map(b => b.toString(16).padStart(2, '0')).join('');
}
const within = (p, ms) => Promise.race([p, new Promise(r => setTimeout(() => r(undefined), ms))]);
function pushCapable() { return 'PushManager' in window && 'Notification' in window && 'serviceWorker' in navigator && !!window.isSecureContext; }
// Never `serviceWorker.ready` without a limit: it waits forever where the worker cannot register (self-signed LAN).
async function swReg() {
  if (!('serviceWorker' in navigator)) return null;
  try { return (await within(navigator.serviceWorker.getRegistration(), 3000)) || null; } catch { return null; }
}
async function localSub(reg) { try { return (await reg.pushManager.getSubscription()) || null; } catch { return null; } }
function keyMatches(sub, publicKey) {
  const k = sub.options && sub.options.applicationServerKey;
  return !k || b64url(k) === publicKey;
}
const subscribe = (reg, publicKey) => reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: keyBytes(publicKey) });
const putSub = sub => api('/api/push/subscription', { method: 'PUT', body: JSON.stringify(sub.toJSON()) });

// Where notifications stand on this phone.
async function pushInfo() {
  if (isIOS() && !standalone()) return { state: 'ios' };
  if (!pushCapable()) return { state: 'unavailable' };
  const reg = await swReg();
  if (!reg) return { state: 'nosw' };
  const r = await api('/api/push');
  if (!r.ok) return { state: 'error', error: r.status === 503 ? r.body.error : '' };
  const s = r.body;
  if (Notification.permission === 'denied') return { state: 'blocked' };
  const sub = await localSub(reg);
  const on = Notification.permission === 'granted' && !!sub && s.subscribed && (await endpointHash(sub.endpoint)) === s.endpointHash;
  return { state: on ? 'on' : 'off', s, reg, sub };
}

// Self-heal (boot, back on screen): permission granted and a subscription in this browser, but the server has none,
// another one, or the key changed. An endpoint the server dropped (404/410) is never put back.
let healing = null;
function reconcilePush() {
  if (!healing) healing = healPush().catch(() => {}).finally(() => { healing = null; });
  return healing;
}
async function healPush() {
  if (!app.me || !pushCapable() || Notification.permission !== 'granted') return;
  const reg = await swReg();
  let sub = reg && await localSub(reg);
  if (!sub) return;
  const r = await api('/api/push');
  if (!r.ok) return;
  const s = r.body;
  if (keyMatches(sub, s.publicKey)) {
    if (s.subscribed && (await endpointHash(sub.endpoint)) === s.endpointHash) return;
  } else {
    await sub.unsubscribe();
    sub = await subscribe(reg, s.publicKey);
  }
  const put = await putSub(sub);
  if (put.status === 409 && put.body.code === 'gone') {
    // The push service dropped this one, but the phone had notifications on (it still holds a subscription):
    // replace it, as Turn on does.
    await sub.unsubscribe().catch(() => {});
    await putSub(await subscribe(reg, s.publicKey));
  }
}

async function dropLocalSub() {
  const reg = await swReg();
  const sub = reg && await localSub(reg);
  if (sub) await within(sub.unsubscribe().catch(() => {}), 3000);
}

// The app is on screen and in front (a desktop window behind others is not): no push for this phone while it
// is, the card and the vibration are enough.
const looking = () => document.visibilityState === 'visible' && document.hasFocus();
function reportPresence(visible) {
  if (!app.me) return;
  const body = JSON.stringify({ visible });
  if (!visible && navigator.sendBeacon && navigator.sendBeacon('/api/presence', new Blob([body], { type: 'application/json' }))) return;
  api('/api/presence', { method: 'POST', body, keepalive: !visible });
}

// A session's notifications go once its conversation is open.
async function closeNotes(id) {
  const reg = await swReg();
  if (!reg || !reg.getNotifications) return;
  try { for (const n of await reg.getNotifications({ tag: `s:${id}` })) n.close(); } catch { /* not supported */ }
}

// The session a tapped notification asked for, if the service worker's message did not reach this page.
async function takeTarget() {
  if (!('caches' in window)) return null;
  try {
    const c = await caches.open(TARGET_CACHE);
    const r = await c.match(TARGET_KEY);
    if (!r) return null;
    await c.delete(TARGET_KEY);
    const t = await r.json();
    return Date.now() - t.at < 120000 && typeof t.sessionId === 'string' ? t.sessionId : null;
  } catch { return null; }
}
function goSession(id) {
  if (!app.me || !id) return;
  if (app.view === 'detail' && app.detailId === id) { loadDetail(false); return; }
  openSession(id);
}

function blockedText() {
  if (isIOS()) return 'Notifications are blocked for Kiteline. Allow them in Settings → Notifications → Kiteline, then come back.';
  const ua = navigator.userAgent;
  if (!/Android/.test(ua)) return "Notifications are blocked for this site. Allow them in the browser's site settings, then come back.";
  const browser = /SamsungBrowser/.test(ua) ? 'Samsung Internet' : /Firefox/.test(ua) ? 'Firefox' : /EdgA/.test(ua) ? 'Edge' : /Chrome/.test(ua) ? 'Chrome' : 'your browser';
  return `Notifications are blocked for this site. Allow them in Settings → Apps → ${browser} → Notifications, or the site settings in the browser, then come back.`;
}

// Settings → Notifications. Re-rendered after every change and when the app comes back on screen. `note`: a line
// to show with the new state (why it changed).
async function renderPush(box, note = '') {
  const gen = box.gen = (box.gen || 0) + 1;
  const row = (t, d, ...rest) => h('li', { class: rest.length ? 'push' : null }, h('span', { class: 'main' }, h('span', { class: 't' }, t), d ? h('span', { class: 'd' }, d) : null), ...rest);
  const put = (...nodes) => { if (box.gen === gen) box.replaceChildren(...nodes.flat().filter(Boolean)); };
  if (!box.firstChild) put(h('ul', { class: 'set' }, row('Push notifications', 'Checking…')));
  const info = await pushInfo();
  if (box.gen !== gen || !box.isConnected) return;
  const say = d => put(h('ul', { class: 'set' }, row('Push notifications', d)));
  switch (info.state) {
    case 'ios': return say('On iPhone, notifications work only in the Home Screen app. Share → Add to Home Screen, open Kiteline from there and sign in again, then turn them on here.');
    case 'unavailable': return say("This browser can't show notifications from Kiteline.");
    case 'nosw': return say('Notifications need a trusted HTTPS address (Tailscale or a tunnel).');
    case 'blocked': return say(blockedText());
    case 'error': {
      const again = h('button', { class: 'btn line', type: 'button', onclick: () => { box.replaceChildren(); renderPush(box); } }, 'Try again');
      return put(h('ul', { class: 'set' }, row('Push notifications', info.error || "Couldn't check notifications. Try again.", again)));
    }
  }
  const kind = originKind();
  const where = kind === 'quick-tunnel'
    ? h('p', { class: 'set-note above', text: 'This address changes each time Kiteline restarts, so notifications stop after a restart. For a fixed address, run kl serve --tailscale (see kl doctor).' })
    : kind === 'localhost' ? h('p', { class: 'set-note above', text: 'Opened on this computer: notifications reach this browser only.' }) : null;
  const privacy = h('p', { class: 'set-note', text: PUSH_PRIVACY });
  const err = h('p', { class: 'err', role: 'alert' });
  if (info.state === 'off') {
    err.textContent = note;
    const on = h('button', { class: 'btn line', type: 'button' }, 'Turn on');
    on.addEventListener('click', () => {
      // The permission prompt comes straight from this tap: browsers refuse it otherwise.
      const asked = Notification.permission === 'default' ? Notification.requestPermission() : Promise.resolve(Notification.permission);
      turnOn(box, info, asked, on, err);
    });
    return put(where, h('ul', { class: 'set' }, row('Push notifications', 'Get a notification when an agent needs you or finishes, even with the app closed.', on, err)), privacy);
  }
  const s = info.s;
  const done = h('p', { class: 'set-msg', role: 'status', text: note });
  const test = h('button', { class: 'btn line', type: 'button' }, 'Send test notification');
  test.addEventListener('click', async () => {
    test.disabled = true; done.textContent = ''; err.textContent = '';
    const r = await api('/api/push/test', { method: 'POST', body: '{}' });
    test.disabled = false;
    if (r.ok) { done.textContent = 'Sent to the push service. It should arrive in a few seconds.'; return; }
    if (r.body.status === 'gone') {
      // The server dropped the subscription: this browser asks for a new one (self-heal), and the state is redrawn.
      await reconcilePush();
      renderPush(box, 'The push service had dropped this subscription. Try the test again.');
      return;
    }
    err.textContent = r.body.error ? `Not sent: ${r.body.error}.` : `Not sent (${r.status}).`;
  });
  const off = h('button', { class: 'textbtn', type: 'button' }, 'Turn off notifications');
  off.addEventListener('click', async () => {
    off.disabled = true; err.textContent = '';
    // Unsubscribed in the browser too, so it stays off even if the server call fails (the service then answers 410).
    try { await info.sub.unsubscribe(); } catch { /* already gone */ }
    const r = await api('/api/push/subscription', { method: 'DELETE' });
    off.disabled = false;
    if (!r.ok) { err.textContent = r.body.error || "Couldn't reach the computer; notifications are off in this browser."; return; }
    renderPush(box);
  });
  const toggle = (title, sub, label, key, value) => {
    const e2 = h('p', { class: 'err', role: 'alert' });
    const b = h('button', { class: 'btn line', type: 'button' }, label);
    b.addEventListener('click', async () => {
      b.disabled = true; e2.textContent = '';
      const r = await api('/api/push/settings', { method: 'PUT', body: JSON.stringify({ [key]: value }) });
      b.disabled = false;
      if (r.ok) renderPush(box); else e2.textContent = r.body.error || `Not saved (${r.status})`;
    });
    return row(title, sub, b, e2);
  };
  put(where,
    h('ul', { class: 'set' },
      h('li', { class: 'push stack' },
        h('span', { class: 'main' }, h('span', { class: 't' }, 'Push notifications'),
          h('span', { class: 'd' }, s.lastError ? `Last notification failed: ${s.lastError}.` : 'On for this phone.')),
        h('span', { class: 'acts' }, test, off), done, err),
      s.showDetails
        ? toggle('Show the command in notifications', 'Shown: the tool and the command too, also on the lock screen.', 'Hide', 'showDetails', false)
        : toggle('Show the command in notifications', 'Hidden: only the agent and the session title.', 'Show', 'showDetails', true),
      s.finished
        ? toggle('When an agent finishes', 'On', 'Turn off', 'finished', false)
        : toggle('When an agent finishes', 'Off', 'Turn on', 'finished', true)),
    privacy);
}

// A browser whose push service is off or unreachable never settles subscribe(); a first registration with the
// push service can take half a minute (seen with FCM on a fresh desktop profile), so wait a minute and say so.
const PUSH_WAIT_MS = 60000;
const PUSH_SLOW_MS = 10000;
const TIMED_OUT = new Error('timed out');

async function turnOn(box, info, asked, btn, err) {
  btn.disabled = true; btn.textContent = 'Turning on…'; err.textContent = '';
  const fail = msg => { btn.disabled = false; btn.textContent = 'Turn on'; err.textContent = msg; };
  let perm;
  // No time limit on the prompt itself: it waits for the person.
  try { perm = await asked; } catch { perm = Notification.permission; }
  if (perm !== 'granted') return renderPush(box); // denied → Blocked; dismissed → still Off
  let timer;
  const slow = setTimeout(() => { if (btn.disabled) btn.textContent = 'Still waiting for the push service…'; }, PUSH_SLOW_MS);
  const deadline = new Promise((_, no) => { timer = setTimeout(() => no(TIMED_OUT), PUSH_WAIT_MS); });
  deadline.catch(() => {});
  const step = p => Promise.race([p, deadline]);
  try {
    const reg = info.reg.active ? info.reg : await within(navigator.serviceWorker.ready, 5000);
    if (!reg) return fail('The app is still starting. Try again in a moment.');
    let sub = await step(localSub(reg));
    if (sub && !keyMatches(sub, info.s.publicKey)) { await step(sub.unsubscribe()); sub = null; }
    if (!sub) sub = await step(subscribe(reg, info.s.publicKey));
    let r = await step(putSub(sub));
    if (r.status === 409 && r.body.code === 'gone') {
      // The browser kept a subscription the push service already dropped: ask for a new one.
      await step(sub.unsubscribe());
      sub = await step(subscribe(reg, info.s.publicKey));
      r = await step(putSub(sub));
    }
    if (!r.ok) return fail(`Couldn't turn on notifications: ${r.body.error || `error ${r.status}`}.`);
    renderPush(box);
  } catch (e) {
    fail(e === TIMED_OUT ? "Couldn't reach the push service. Try again." : `Couldn't turn on notifications: ${(e && e.message) || 'the browser refused'}.`);
  } finally {
    clearTimeout(timer); clearTimeout(slow);
  }
}

// ---------- Screens: settings ----------
async function settings(push = true) {
  if (push) history.pushState({ settings: 1 }, '', '/?settings');
  setView('settings');
  show(h('h1', { class: 'title', text: 'Settings' }));
  const r = await api('/api/devices');
  if (app.view !== 'settings') return;
  const devices = r.ok ? r.body.devices || [] : [];
  const ios = isIOS();
  const notif = app.pushBox = h('div', { class: 'notif' });
  const row = (t, d, cls) => h('li', { class: cls }, h('span', { class: 'main' }, h('span', { class: 't' }, t), d ? h('span', { class: 'd' }, d) : null));
  const seen = iso => { const a = ago(iso); return a === 'now' ? 'seen now' : `seen ${a} ago`; };
  const signErr = h('p', { class: 'err signout-err', role: 'alert' });
  show(h('h1', { class: 'title', text: 'Settings' }),
    h('div', { class: 'head' }, 'Devices', r.ok ? h('span', { class: 'n', text: String(devices.length) }) : null),
    r.ok ? null : h('p', { class: 'err load-err', role: 'alert', text: "Couldn't load the devices. Check the connection, then open Settings again." }),
    h('ul', { class: 'set' }, devices.map(d => row(
      [d.name, d.current ? h('span', { class: 'me', text: 'this phone' }) : null],
      [`${d.status.charAt(0).toUpperCase()}${d.status.slice(1)}, ${seen(d.lastSeenAt)} · `, h('span', { class: 'm', text: d.id })]))),
    h('p', { class: 'cap-note', text: 'To remove a device, on your computer:' }),
    desk('kl devices revoke <id>'),
    r.ok ? commitSetting(devices) : null,
    h('div', { class: 'head' }, 'Notifications'), notif,
    // On an iPhone outside the Home Screen app, the Notifications part already says how to add it.
    standalone() || ios ? null : [h('div', { class: 'head' }, 'Home screen'),
      h('ul', { class: 'set' }, row('Add to Home screen', 'Browser menu → Install app / Add to Home screen.'))],
    h('div', { class: 'head' }, 'About'),
    h('ul', { class: 'set' },
      h('li', { class: 'short' }, h('span', { class: 'main', text: 'Version' }), h('span', { class: 'v', text: app.version || '' })),
      h('li', { class: 'short' }, h('span', { class: 'main', text: 'Connection' }), h('span', { class: 'v', text: location.origin }))),
    h('button', { class: 'signout', type: 'button', onclick: () => signOut(signErr) }, 'Sign out this phone'), signErr);
  renderPush(notif);
}

// ---------- Screens: new session ----------
// Agent (only those installed on the computer), folder (recent ones, or typed: the server checks it), an
// optional first message. Start → the new session's conversation, which replaces this page in the history.
async function newSession(push = true) {
  if (push) history.pushState({ new: 1 }, '', '/?new');
  setView('new');
  const title = h('h1', { class: 'title', text: 'New session' });
  show(title, h('p', { class: 'lede', text: 'Loading…' }));
  const r = await api('/api/folders');
  if (app.view !== 'new') return;
  if (r.status === 401 || r.status === 403) return boot();
  if (!r.ok) {
    show(title, h('p', { class: 'err load-err', role: 'alert', text: r.body.error || "Couldn't load the folders. Check the connection, then try again." }));
    return;
  }
  const agents = r.body.agents || [];
  const folders = r.body.folders || [];
  if (!agents.length) {
    show(title, h('p', { class: 'lede', text: 'Neither Claude Code nor Codex is installed on the computer. Install one, then come back.' }));
    return;
  }
  let agent = agents[0].id;
  const chips = agents.map(a => h('button', { class: 'chip', type: 'button', 'data-k': a.id, 'aria-pressed': String(a.id === agent) }, a.name));
  for (const c of chips) c.addEventListener('click', () => { agent = c.dataset.k; for (const x of chips) x.setAttribute('aria-pressed', String(x === c)); });
  const input = h('input', { class: 'field', id: 'nf-folder', type: 'text', placeholder: '~/projects/app', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false', 'aria-describedby': 'nf-folder-hint' });
  const picks = folders.map(f => h('li', {}, h('button', { class: 'pick', type: 'button', 'data-path': f.path, 'aria-pressed': 'false' }, h('span', { class: 'm', text: f.label }))));
  const mark = () => { for (const li of picks) { const b = li.firstChild; b.setAttribute('aria-pressed', String(b.dataset.path === input.value.trim())); } };
  for (const li of picks) li.firstChild.addEventListener('click', () => { input.value = li.firstChild.dataset.path; mark(); });
  input.addEventListener('input', mark);
  if (folders.length) { input.value = folders[0].path; mark(); }
  const prompt = h('textarea', { class: 'field', id: 'nf-prompt', rows: 3, placeholder: 'What should it do? You can also send this later.' });
  const err = h('p', { class: 'err', id: 'nf-err', role: 'alert' });
  const status = h('p', { class: 'nf-status', role: 'status' });
  const start = h('button', { class: 'btn wide', type: 'submit' }, 'Start');
  const invalid = on => {
    if (on) { input.setAttribute('aria-invalid', 'true'); input.setAttribute('aria-describedby', 'nf-folder-hint nf-err'); input.focus(); }
    else { input.removeAttribute('aria-invalid'); input.setAttribute('aria-describedby', 'nf-folder-hint'); }
  };
  input.addEventListener('input', () => invalid(false));
  let busy = false;
  const form = h('form', {
    class: 'newform',
    onsubmit: async e => {
      e.preventDefault();
      if (busy) return;
      err.textContent = '';
      invalid(false);
      const folder = input.value.trim();
      if (!folder) { err.textContent = 'Choose a folder.'; invalid(true); return; }
      const text = prompt.value;
      const body = { agent, folder, prompt: text.trim() ? text : undefined };
      // The same start again (after no connection) keeps its id: the computer never starts it twice.
      const same = JSON.stringify(body);
      if (!app.newStart || app.newStart.same !== same) app.newStart = { same, id: newId() };
      body.startId = app.newStart.id;
      busy = true; start.disabled = true;
      const name = (agents.find(a => a.id === agent) || {}).name || agent;
      status.textContent = `Starting ${name}…`;
      const slow = setTimeout(() => { status.textContent = 'Still starting… You can leave this page: the session will appear in the list.'; }, 10000);
      const res = await api('/api/sessions', { method: 'POST', body: JSON.stringify(body) },
        'No connection. Tap Start again: it will not start twice.');
      clearTimeout(slow);
      busy = false; start.disabled = false; status.textContent = '';
      // The person may have left the sheet meanwhile: the result still counts, and is told where they are.
      const here = app.view === 'new' && form.isConnected;
      if (!res.ok) {
        if (!res.offline) app.newStart = null; // fixed and tried again: a new start
        const why = res.body.error || `Not started (${res.status})`;
        if (!here) { toast(`${name} did not start: ${why}`); return; }
        err.textContent = why;
        if (FOLDER_ERRORS.includes(res.body.code)) invalid(true);
        return;
      }
      app.newStart = null;
      const id = res.body.id;
      if (body.prompt) app.starts.set(body.startId, { id, text, name });
      loadSessions();
      if (here) {
        // Opened from the list: Back returns there. From a direct link there is no list entry to go back to.
        history.replaceState(history.state && history.state.new ? { s: id } : null, '', `/?s=${encodeURIComponent(id)}`);
      } else toast(`${name} started in ${folder}.`, { label: 'Open', run: () => openSession(id) });
      if (body.prompt) {
        const p = res.body.prompt;
        if (p && p.status !== 'pending') startOutcome(body.startId, p);
        else checkStart(body.startId);
      }
      if (here) openSession(id, false);
    },
  },
  h('div', { class: 'nf' },
    h('div', { class: 'nf-label', id: 'nf-agent' }, 'Agent'),
    h('div', { class: 'chips', role: 'group', 'aria-labelledby': 'nf-agent' }, chips)),
  h('div', { class: 'nf' },
    h('label', { class: 'nf-label', for: 'nf-folder', text: 'Folder' }), input,
    h('p', { class: 'nf-hint', id: 'nf-folder-hint', text: 'A folder in your home folder on the computer.' })),
  folders.length ? [h('div', { class: 'head', id: 'nf-recent' }, 'Recent folders'), h('ul', { class: 'picks', 'aria-labelledby': 'nf-recent' }, picks)] : null,
  h('div', { class: 'nf' }, h('label', { class: 'nf-label', for: 'nf-prompt', text: 'First message (optional)' }), prompt),
  h('div', { class: 'nf' }, err, status, start));
  show(title, form);
}

// ---------- New session: the first message's outcome, also after leaving the sheet ----------
const FOLDER_ERRORS = ['no_folder', 'bad_folder', 'not_a_folder', 'folder_refused'];
app.starts = new Map(); // startId → { id, text, name, timer } while the first message is on its way
function startNote(id) { try { return localStorage.getItem(`kl_note_${id}`) || ''; } catch { return ''; } }
function setStartNote(id, text) {
  try { if (text) localStorage.setItem(`kl_note_${id}`, text); else localStorage.removeItem(`kl_note_${id}`); } catch { /* storage off */ }
}

// The event stream's `start` event, or /api/starts/<id>: delivered, or why not.
function startOutcome(startId, prompt) {
  const p = app.starts.get(startId);
  if (!p || !prompt || prompt.status === 'pending') return;
  app.starts.delete(startId);
  clearTimeout(p.timer);
  const open = app.view === 'detail' && app.detailId === p.id;
  if (!prompt.error) { if (open) loadDetail(false); return; }
  // Keep the message for the composer (never over a draft already there) and say why.
  const key = `kl_draft_${p.id}`;
  try { if (!localStorage.getItem(key)) localStorage.setItem(key, p.text); } catch { /* storage off */ }
  setStartNote(p.id, `Started. The first message was not sent: ${prompt.error}`);
  const ta = $('#msg'), err = $('.composer .err');
  if (open && ta && err) {
    if (!ta.value) { try { ta.value = localStorage.getItem(key) || ''; } catch { /* */ } ta.style.height = 'auto'; ta.style.height = `${ta.scrollHeight + 2}px`; }
    err.textContent = startNote(p.id);
  } else if (!open) toast(`${p.name}: the first message was not sent. It is waiting in the session.`, { label: 'Open', run: () => openSession(p.id) });
}

// Without the event stream (or if it missed it), ask now and then. Never starts anything.
function checkStart(startId, n = 0) {
  const p = app.starts.get(startId);
  if (!p) return;
  p.timer = setTimeout(async () => {
    const r = await api(`/api/starts/${encodeURIComponent(startId)}`);
    if (r.ok && r.body.prompt) startOutcome(startId, r.body.prompt);
    else if (r.status === 404) app.starts.delete(startId);
    if (app.starts.has(startId) && n < 12) checkStart(startId, n + 1);
  }, 8000);
}

let toastTimer = 0;
function toast(text, action) {
  let el = $('#toast');
  if (!el) { el = h('div', { class: 'toast', id: 'toast', role: 'status' }); document.body.append(el); }
  clearTimeout(toastTimer);
  const close = () => { el.hidden = true; el.replaceChildren(); };
  el.replaceChildren(h('span', { text }),
    action ? h('button', { class: 'textbtn', type: 'button', onclick: () => { close(); action.run(); } }, action.label) : null,
    h('button', { class: 'textbtn', type: 'button', 'aria-label': 'Dismiss', onclick: close }, 'OK'));
  el.hidden = false;
  toastTimer = setTimeout(close, 15000);
}

// ---------- Navigation ----------
function back() {
  if (history.state && (history.state.s || history.state.settings || history.state.new)) { history.back(); return; }
  // Opened directly from a link: Screen goes back to its conversation, everything else to the list.
  const q = new URLSearchParams(location.search);
  history.replaceState(null, '', (app.view === 'screen' || app.view === 'changes') && q.get('s') ? `/?s=${encodeURIComponent(q.get('s'))}` : '/');
  route();
}

function route() {
  const q = new URLSearchParams(location.search);
  if (q.get('s') && q.has('screen')) return openScreen(q.get('s'), false);
  if (q.get('s') && q.has('changes')) return openChanges(q.get('s'), false, q.get('file'));
  if (q.get('s')) return openSession(q.get('s'), false);
  if (q.has('settings')) return settings(false);
  if (q.has('new')) return newSession(false);
  setView('list');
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
  es.addEventListener('start', e => {
    let v = null;
    try { v = JSON.parse(e.data); } catch { /* not ours */ }
    if (v && v.startId) startOutcome(v.startId, v.prompt);
  });
  es.addEventListener('approvals', e => {
    app.gotEvent = true;
    if (e.data !== app.approvalsV) loadApprovals();
  });
  es.addEventListener('error', () => {
    setConn(OFFLINE);
    if (es.readyState === EventSource.CLOSED) { app.events = null; setTimeout(boot, 5000); }
  });
}

// Ages ("14m", "asked 2m ago") also move on when no data changes.
setInterval(() => { if (app.view === 'list' && app.me && document.visibilityState === 'visible') renderList(); }, 30000);

document.addEventListener('visibilitychange', () => {
  const on = document.visibilityState === 'visible';
  reportPresence(looking());
  if (!on || !app.me) return;
  loadSessions(); loadApprovals(); if (app.view === 'detail') loadDetail(false);
  reconcilePush();
  takeTarget().then(goSession);
  // Back from the system settings (permission changed) or from a test notification.
  if (app.view === 'settings' && app.pushBox && app.pushBox.isConnected) renderPush(app.pushBox);
});
window.addEventListener('pagehide', () => reportPresence(false));
window.addEventListener('focus', () => reportPresence(looking()));
window.addEventListener('blur', () => reportPresence(false));
setInterval(() => { if (looking()) reportPresence(true); }, 20000);
// A tapped notification, sent by the service worker to this open page.
if ('serviceWorker' in navigator) {
  navigator.serviceWorker.addEventListener('message', e => {
    if (e.data && e.data.type === 'open' && typeof e.data.sessionId === 'string') { takeTarget(); goSession(e.data.sessionId); }
  });
}
window.addEventListener('popstate', () => app.me && route());
$('#back').addEventListener('click', back);
$('#menu').addEventListener('click', () => settings());

// ---------- Boot ----------
async function boot() {
  const m = location.hash.match(/pair=([\w-]+)/);
  if (m) { sessionStorage.setItem('kl_pair', m[1]); history.replaceState(null, '', location.pathname + location.search); }
  const r = await api('/api/auth/status');
  // A proxy error page (502, not JSON) is "offline", not "no password yet".
  if (!r.ok) { setConn(OFFLINE); setTimeout(boot, 5000); return; }
  setConn('');
  app.version = r.body.version;
  const d = r.body.device;
  if (!r.body.passwordSet) return needSetup();
  if (!d || d.status !== 'approved') forget();
  if (!d) {
    app.me = null;
    const code = sessionStorage.getItem('kl_pair');
    if (code && r.body.pairWithoutPassword) {
      // One-time QR/link: no password needed.
      setView('signin');
      app.pairing = true;
      show(h('h1', { class: 'lede spaced', text: 'Signing in with the pairing code…' }));
      const a = await api('/api/auth', { method: 'POST', body: JSON.stringify({ password: '', pairCode: code }) });
      if (!a.offline) sessionStorage.removeItem('kl_pair'); // offline: the code is still good for the next try
      if (a.status === 200) return boot();
      return signIn(a.body.error || 'Pairing code not accepted. Sign in with the password.', r.body.pairWithoutPassword);
    }
    return signIn('', r.body.pairWithoutPassword);
  }
  if (d.status !== 'approved') { app.me = null; return pending(d); }
  // Already in the app (the event stream closed and came back): keep the view and anything typed in it.
  const resume = !!app.me && ['list', 'detail', 'screen', 'changes', 'settings', 'paired', 'new'].includes(app.view);
  app.me = d;
  reportPresence(looking());
  reconcilePush();
  await Promise.all([loadSessions(), loadApprovals()]);
  if (resume) { if (app.view === 'detail') loadDetail(false); listen(); return; }
  if (app.pairing) { app.pairing = false; paired(); } else route();
  listen();
  takeTarget().then(goSession);
}

if ('serviceWorker' in navigator && window.isSecureContext) navigator.serviceWorker.register('/sw.js').catch(() => {});
boot();
