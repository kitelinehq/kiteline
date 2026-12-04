// End-to-end UI test: real `kl` server + fixture transcripts + the web app running in jsdom.
// Run: (cd web/test && npm install && node ui.test.js)   needs target/debug/kl built.
import { JSDOM, ResourceLoader, VirtualConsole, CookieJar } from 'jsdom';
import { spawn, execFileSync } from 'node:child_process';
import net from 'node:net';
import http from 'node:http';
import crypto from 'node:crypto';
import vm from 'node:vm';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import assert from 'node:assert/strict';

const KL = path.resolve(import.meta.dirname, '../../target/debug/kl');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'kl-ui-'));
// The test server must see the fixture and nothing of this machine. Discovery turns OpenCode on only when an
// `opencode` binary is on PATH (its sessions live outside KITELINE_AGENT_HOME), so leave those dirs out.
const PATH = (process.env.PATH || '').split(path.delimiter).filter(d => d && !fs.existsSync(path.join(d, 'opencode'))).join(path.delimiter);
const env = { ...process.env, PATH, KITELINE_HOME: path.join(root, 'data'), KITELINE_AGENT_HOME: path.join(root, 'home'), KL_LOG: 'warn' };
const PORT = 20000 + Math.floor(Math.random() * 20000);
const BASE = `http://127.0.0.1:${PORT}`;
const ABC = 'claude%3Aabc';
const HISTORY = 8; // extra history sessions: 10 in all, so "Show 10 older" opens more than 8 rows
let failures = 0, passes = 0;

const minsAgo = m => new Date(Date.now() - m * 60000).toISOString();
const line = o => JSON.stringify(o) + '\n';
const transcript = path.join(root, 'home/.claude/projects/-work-app/abc.jsonl');
const say = (text, mins = 0) => fs.appendFileSync(transcript, line({ type: 'user', sessionId: 'abc', timestamp: minsAgo(mins), message: { role: 'user', content: text } }));

function fixture() {
  fs.mkdirSync(path.dirname(transcript), { recursive: true });
  fs.writeFileSync(transcript,
    line({ type: 'user', sessionId: 'abc', cwd: '/work/app', timestamp: minsAgo(180), message: { role: 'user', content: 'Fix the login bug <script>alert(1)</script>' } }) +
    line({ type: 'assistant', sessionId: 'abc', timestamp: minsAgo(179), message: { role: 'assistant', model: 'claude-opus-5-5', content: [{ type: 'text', text: 'Done. **Root cause**: `token` expiry.\n\n```js\nif (a < b) ok();\n```\n\n- one\n- two' }] } }));
  const cdir = path.join(root, 'home/.codex/sessions/2026/11/05');
  fs.mkdirSync(cdir, { recursive: true });
  fs.writeFileSync(path.join(cdir, 'rollout-2026-11-05T09-00-00-019a0c3e-1111-7222-8333-444455556666.jsonl'),
    line({ type: 'session_meta', payload: { cwd: '/work/api' } }) +
    line({ type: 'response_item', payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'Speed up the API tests' }] } }));
  for (let i = 1; i <= HISTORY; i++) {
    const dir = path.join(root, `home/.claude/projects/-work-old-${i}`);
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(path.join(dir, `old${i}.jsonl`),
      line({ type: 'user', sessionId: `old${i}`, cwd: `/work/old-${i}`, timestamp: minsAgo(60 * 24 * i), message: { role: 'user', content: `Archived task ${i}` } }));
  }
}

const sleep = ms => new Promise(r => setTimeout(r, ms));
async function until(fn, what, ms = 8000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { const v = await fn(); if (v) return v; await sleep(50); }
  throw new Error(`timed out waiting for ${what}`);
}

async function step(name, fn) {
  try { await fn(); passes++; console.log(`PASS  ${name}`); } catch (e) { failures++; console.log(`FAIL  ${name}\n      ${e.stack.split('\n').slice(0, process.env.KL_TEST_VERBOSE ? 20 : 3).join('\n      ')}`); }
}

const scriptErrors = [];
const windows = []; // closed before the server stops, so no page polls a dead server
const json = (body, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
let jar = new CookieJar();

// A stand-in push service on 127.0.0.1 (the server may post only there: KL_PUSH_TEST_ENDPOINT). It answers
// `pushMock.status` and counts what it got; the payload is encrypted, tests/e2e/push.sh decrypts it.
const pushMock = { status: 201, got: 0 };
const pushServer = http.createServer((req, res) => { req.resume(); req.on('end', () => { pushMock.got++; res.writeHead(pushMock.status).end(); }); });
// Node closes idle keep-alive connections after 5 s by default. Tests that wait ~5 s between pushes (the test-notification
// limit) would then race the server's pooled connection being closed and see "could not reach the push service".
pushServer.keepAliveTimeout = 60000;
await new Promise(r => pushServer.listen(0, '127.0.0.1', r));
const PUSH_ORIGIN = `http://127.0.0.1:${pushServer.address().port}`;
const uaKey = crypto.createECDH('prime256v1'); uaKey.generateKeys();
const P256DH = uaKey.getPublicKey().toString('base64url');
const AUTH = crypto.randomBytes(16).toString('base64url');

/** A browser with Web Push (Notification, PushManager, a service worker registration). `o` records what the app
 *  did: o.asked (permission prompts), o.subscribed / o.unsubscribed (counts), o.key (applicationServerKey),
 *  o.closed (notification tags closed), o.sw.message (the app's handler for service worker messages). */
function pushBrowser(w, o) {
  Object.assign(o, { asked: 0, subscribed: o.subscribed || 0, unsubscribed: 0, closed: [], sw: {} });
  Object.defineProperty(w, 'isSecureContext', { configurable: true, value: true });
  Object.defineProperty(w.crypto, 'subtle', { configurable: true, value: globalThis.crypto.subtle });
  if (!w.TextEncoder) w.TextEncoder = TextEncoder;
  w.PushManager = class {};
  w.Notification = class {};
  w.Notification.permission = o.permission || 'default';
  w.Notification.requestPermission = async () => { o.asked++; w.Notification.permission = o.answer || 'granted'; return w.Notification.permission; };
  const makeSub = (endpoint, key) => {
    const sub = { endpoint, options: { applicationServerKey: key },
      toJSON: () => ({ endpoint, expirationTime: null, keys: { p256dh: P256DH, auth: AUTH } }),
      unsubscribe: async () => { o.unsubscribed++; if (o.current === sub) o.current = null; return true; } };
    return sub;
  };
  if (o.existing) o.current = makeSub(o.existing.endpoint, o.existing.key);
  const reg = {
    active: {},
    pushManager: {
      getSubscription: async () => o.current || null,
      subscribe: async opts => { o.subscribed++; o.key = Buffer.from(opts.applicationServerKey).toString('base64url'); o.current = makeSub(`${PUSH_ORIGIN}/push/ui-${crypto.randomUUID()}`, opts.applicationServerKey.buffer); return o.current; },
    },
    getNotifications: async ({ tag }) => [{ close: () => o.closed.push(tag) }],
  };
  Object.defineProperty(w.navigator, 'serviceWorker', { configurable: true, value: {
    getRegistration: async () => (o.noWorker ? undefined : reg), ready: new Promise(() => {}), register: async () => reg,
    addEventListener: (k, f) => { o.sw[k] = f; },
  } });
}

/** Open the app in jsdom: fetch bound to the cookie jar with an optional stub (`w.__stub`), a manual
 *  EventSource (`w.__es.emit`), a settable guard clock (`w.__clock` drives performance.now), with
 *  `reduce` a phone that asks for reduced motion, with `push` a browser that has Web Push (see pushBrowser)
 *  and with `ua` another user agent. */
async function open(url, { reduce = false, stub = null, push = null, ua = null } = {}) {
  const virtualConsole = new VirtualConsole();
  virtualConsole.on('jsdomError', e => scriptErrors.push(e.message));
  virtualConsole.on('error', e => scriptErrors.push(String(e)));
  const myJar = jar;
  const dom = await JSDOM.fromURL(url, {
    runScripts: 'dangerously', resources: new ResourceLoader(ua ? { userAgent: ua } : {}), pretendToBeVisual: true, virtualConsole, cookieJar: myJar,
    beforeParse(w) {
      const real = async (u, opts = {}) => {
        const headers = { ...(opts.headers || {}), cookie: myJar.getCookieStringSync(u) };
        if (opts.method && opts.method !== 'GET') headers.origin = w.location.origin;
        const res = await fetch(u, { ...opts, headers });
        for (const c of res.headers.getSetCookie()) myJar.setCookieSync(c, u);
        return res;
      };
      w.__stub = stub;
      w.fetch = async (p, opts = {}) => {
        const u = new URL(p, w.location.href).href;
        if (w.__stub) { const r = await w.__stub(u, opts, real); if (r) return r; }
        return real(u, opts);
      };
      w.EventSource = class { constructor() { w.__es = this; this.readyState = 1; this.l = {}; } addEventListener(k, f) { (this.l[k] ||= []).push(f); } close() { this.readyState = 2; } emit(k, data) { (this.l[k] || []).forEach(f => f({ data })); } };
      w.EventSource.CLOSED = 2;
      w.matchMedia = q => ({ matches: reduce && /prefers-reduced-motion: reduce/.test(q), addEventListener() {} });
      w.scrollTo = () => {};
      if (push) pushBrowser(w, push);
      const realNow = w.performance.now.bind(w.performance);
      w.__clock = null;
      Object.defineProperty(w.performance, 'now', { configurable: true, value: () => (w.__clock == null ? realNow() : w.__clock) });
    },
  });
  windows.push(dom.window);
  return dom;
}

fixture();
execFileSync(KL, ['setup', '--password-stdin'], { env, input: 'correct horse\n' });
fs.writeFileSync(path.join(root, 'data', 'config.toml'), 'codex_server = false\nscan_interval_secs = 1\n');
const server = spawn(KL, ['serve', '--port', String(PORT)], { env: { ...env, KL_PUSH_TEST_ENDPOINT: PUSH_ORIGIN }, stdio: ['ignore', 'inherit', 'inherit'] });
// Stands in for a live Claude process (Claude's own ~/.claude/sessions/<pid>.json names it). Detached: no terminal.
const agent = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1e6)'], { detached: true, stdio: 'ignore' });
const liveRecord = path.join(root, 'home/.claude/sessions', `${agent.pid}.json`);
const live = status => { fs.mkdirSync(path.dirname(liveRecord), { recursive: true }); fs.writeFileSync(liveRecord, JSON.stringify({ pid: agent.pid, sessionId: 'abc', status, cwd: '/work/app' })); };
process.on('exit', () => { server.kill('SIGKILL'); agent.kill('SIGKILL'); });
process.on('uncaughtException', e => { console.log(`FAIL  uncaught: ${e.stack}`); process.exit(1); });
try {
  for (let i = 0; i < 100; i++) { try { if ((await fetch(`${BASE}/api/health`)).ok) break; } catch {} await sleep(100); }

  let dom, doc, w;
  const use = d => { dom = d; doc = d.window.document; w = d.window; };
  const $ = s => doc.querySelector(s);
  const $$ = s => [...doc.querySelectorAll(s)];
  const view = () => $('main').dataset.view;
  const texts = s => $$(s).map(e => e.textContent);
  const visible = el => !!el && !el.closest('[hidden]');
  const submit = form => form.dispatchEvent(new w.Event('submit', { cancelable: true }));
  const type = (el, v) => { el.value = v; el.dispatchEvent(new w.Event('input')); };
  const serverSessions = async () => (await (await w.fetch('/api/sessions')).json());
  const serverApprovals = async () => (await (await w.fetch('/api/approvals')).json());
  async function emitSessions(pred, what) {
    const b = await until(async () => { const b = await serverSessions(); return pred(b.sessions) && b; }, what, 10000);
    w.__es.emit('sessions', b.v);
  }
  async function emitApprovals(n) {
    const b = await until(async () => { const b = await serverApprovals(); return b.approvals.length === n && b; }, `${n} approvals on the server`);
    w.__es.emit('approvals', b.v);
  }
  async function back(to) { $('#back').click(); await until(() => view() === to, `back to ${to}`); }
  /** A permission request from the agent, as Claude Code's hook sends it. Destroying the socket withdraws it. */
  async function ask(command, session = 'abc') {
    const n = (await serverApprovals()).approvals.length;
    const sock = net.createConnection(path.join(root, 'data', 'kl.sock'));
    const hook = { reply: '', sock };
    sock.on('data', d => { hook.reply += d; });
    await new Promise(r => sock.on('connect', r));
    sock.write(JSON.stringify({ hook_event_name: 'PermissionRequest', session_id: session, cwd: '/work/app', permission_mode: 'default',
      tool_name: 'Bash', tool_input: { command }, transcript_path: '/secret/x.jsonl' }) + '\n');
    await emitApprovals(n + 1);
    return hook;
  }
  const cardFor = cmd => $$('.card').find(c => c.querySelector('.cap pre code').textContent === cmd);
  // Close the event stream: the app retries 5 s later and must keep the view as it is.
  async function restartStream() {
    const old = w.__es;
    old.readyState = 2; old.emit('error');
    assert.equal($('#conn').textContent, 'Offline, retrying');
    await until(() => w.__es !== old, 'a new event stream', 8000);
  }

  await step('first visit shows the pairing screen', async () => {
    use(await open(`${BASE}/`));
    await until(() => $('#pw'), 'password field');
    assert.equal(view(), 'signin');
    assert.deepEqual(texts('h1'), ['Pair this phone']);
    assert.equal($('.desk').textContent, '$ kl pair');
    assert.equal($('.cap-note').textContent, 'The code works once, for 10 minutes. No password needed.');
    assert.equal($('label[for=pw]').textContent, 'Or sign in with the Kiteline password');
    assert.match($('.hint').textContent, /the computer must approve this phone/);
    assert.ok(!$('#brand').hidden && $('#back').hidden && $('#menu').hidden, 'brand only in the header');
  });

  let deviceId;
  await step('wrong password shows error, right one goes to waiting with the approve command', async () => {
    $('#pw').value = 'wrong horse'; submit($('form'));
    await until(() => /wrong password/.test($('.err')?.textContent || ''), 'error text');
    $('#pw').value = 'correct horse'; submit($('form'));
    const cmd = await until(() => view() === 'pending' && $('.desk')?.textContent, 'approve command');
    assert.match(cmd, /^\$ kl devices approve \S+$/);
    deviceId = cmd.split(' ').pop();
    assert.deepEqual(texts('h1'), ['Approve this phone on your computer']);
    assert.equal($('.waiting').textContent, 'This page continues by itself once approved.');
    assert.ok($$('button').some(b => b.textContent === 'Use a different password'));
  });

  await step('CLI approval → paired screen, which stays through a stream restart → Open sessions → empty list', async () => {
    execFileSync(KL, ['devices', 'approve', deviceId], { env });
    await until(() => view() === 'paired', 'paired screen', 10000);
    assert.deepEqual(texts('h1'), ['This phone is paired']);
    const k = $('.slot.paired svg.kite');
    assert.equal(k.getAttribute('aria-hidden'), 'true');
    assert.equal(k.dataset.pose, 'allowed');
    assert.equal(k.querySelectorAll('.k-confetti > *').length, 5);
    assert.equal($('.host').textContent, w.location.host);
    assert.ok($('#back').hidden && $('#menu').hidden, 'brand only in the header');
    const ids = (await serverSessions()).sessions.map(s => s.id);
    assert.equal(ids.filter(id => !/^(claude|codex):/.test(id)).length, 0, 'only fixture sessions (no host OpenCode)');
    assert.equal(ids.length, HISTORY + 2);
    await restartStream();
    await sleep(200);
    assert.equal(view(), 'paired', 'the paired screen never advances by itself');
    assert.equal($('#conn').textContent, '');
    $$('button').find(b => b.textContent === 'Open sessions').click();
    await until(() => view() === 'list' && visible($('.older')), 'list');
    assert.deepEqual(texts('h1'), ['Sessions']);
    assert.equal($('.slot.empty h2').textContent, 'No agent is running');
    assert.equal($('.slotwrap .desk').textContent, '$ claude');
    assert.equal($('.older').textContent, `Show ${HISTORY + 2} older`);
    assert.ok($('.tools').hidden, 'no search row with no visible rows');
    assert.ok(!$('#menu').hidden && $('#menu').textContent === 'Settings');
  });

  await step('more than 8 rows → search and agent chips narrow the list', async () => {
    $('.older').click();
    await until(() => $$('.row').length === HISTORY + 2, 'history rows');
    assert.ok(texts('.head').includes(`History${HISTORY + 2}`));
    assert.ok(!$('.tools').hidden, 'search row shows above 8 rows');
    assert.deepEqual(texts('.chip'), ['All', 'Claude', 'Codex']);
    $$('.chip').find(c => c.textContent === 'Codex').click();
    await until(() => $$('.row').length === 1, 'codex only');
    assert.equal($$('.chip').find(c => c.textContent === 'Codex').getAttribute('aria-pressed'), 'true');
    $$('.chip').find(c => c.textContent === 'All').click();
    const s = $('input[type=search]');
    type(s, 'login');
    await until(() => $$('.row').length === 1, 'search');
    type(s, 'no such words');
    await until(() => visible($('.nomatch')), 'no match line');
    assert.equal($('.nomatch').textContent, 'No sessions match.');
    type(s, '');
    await until(() => $$('.row').length === HISTORY + 2, 'all rows again');
  });

  await step('conversation renders Markdown safely, as a document', async () => {
    $$('.row').find(i => /login/.test(i.textContent)).click();
    await until(() => $$('.log .msg').length === 2, 'messages');
    const log = $('.log');
    assert.equal(log.querySelectorAll('script').length, 0, 'no script element from message text');
    assert.match(log.textContent, /<script>alert\(1\)<\/script>/, 'shown as text');
    assert.equal(log.querySelector('strong').textContent, 'Root cause');
    assert.equal(log.querySelector('pre code').textContent, 'if (a < b) ok();');
    assert.equal(log.querySelector('pre').getAttribute('tabindex'), '0', 'a scrollable code block can take focus');
    assert.equal(log.querySelectorAll('li').length, 2);
    assert.ok(log.querySelector('.msg.you .body'), 'your message in a raised block');
    assert.ok(log.firstElementChild.classList.contains('when'), 'a time stamp before the first message');
    assert.match(log.firstElementChild.textContent, /^(\d+ \S+ )?\d\d:\d\d$/);
    assert.equal($$('.when').length, 1, 'no stamp between messages a minute apart');
    assert.equal(w.location.search, `?s=${ABC}`);
    assert.ok(!$('#back').hidden && $('#backlabel').textContent === 'Sessions', 'back button');
    assert.deepEqual(texts('h1'), [$('h1.otitle').textContent]);
    assert.match($('.metaline').textContent, /^Not runningClaudeapp · claude-opus-5-5$/);
  });

  await step('live update: transcript grows → phone shows the new message after an event', async () => {
    say('thanks');
    await emitSessions(ss => ss.find(s => s.id === 'claude:abc').lastPrompt === 'thanks', 'server rescanned');
    await until(() => $$('.log .msg').length === 3, 'third message', 5000);
    assert.equal($$('.when').length, 2, 'a stamp after a pause of 10 minutes or more');
  });

  await step('history session: composer explains it is not running', async () => {
    await until(() => /Not running/.test($('.composer')?.textContent || ''), 'composer note');
    assert.equal($('#msg'), null, 'no message box for a session that is not running');
  });

  await step('typing session: Sending… → Delivered ✓ on the transcript copy; text typed meanwhile stays; failure keeps the text and the delivery id', async () => {
    let sendMode = 'ok';
    const ids = [];
    w.__stub = async (u, opts, real) => {
      const p = new URL(u).pathname;
      if (p === `/api/sessions/${ABC}` && (!opts.method || opts.method === 'GET')) {
        const b = await (await real(u, opts)).json();
        if (b.same) return json(b);
        b.terminal = { kind: 'tmux', canType: true, keys: true };
        b.session.liveState = 'working';
        return json(b);
      }
      if (p === `/api/sessions/${ABC}/send`) {
        ids.push(JSON.parse(opts.body).deliveryId);
        if (sendMode === 'offline') throw new TypeError('network down');
        await sleep(300);
        return json({ status: 'delivered', via: 'tmux' });
      }
    };
    await back('list');
    $$('.row').find(i => /login/.test(i.textContent)).click();
    const ta = await until(() => $('#msg'), 'message box');
    assert.equal(ta.getAttribute('rows'), '1');
    assert.equal($('label[for=msg]').textContent, 'Message');
    assert.deepEqual($$('.composer .acts > *').map(e => e.textContent), ['Screen', '', 'Stop', 'Send']);
    assert.ok(!$('#stop').hidden, 'Stop while Working');
    const sent = 'Fix the header \nand run the tests'; // the server shows it without the trailing space
    type(ta, sent); submit($('.composer form'));
    const mine = () => $$('.msg.you').filter(m => /^Fix the header/.test(m.querySelector('.body').textContent));
    assert.equal(mine().length, 1, 'shown at once');
    assert.equal(mine()[0], $$('.log .msg').at(-1), 'local copy where it was sent');
    await until(() => mine()[0].querySelector('.dlv')?.textContent === 'Sending…', 'Sending…');
    assert.equal(mine()[0].querySelector('.dlv').getAttribute('role'), 'status');
    type(ta, 'typed meanwhile');
    await until(() => /^Delivered ✓ \d\d:\d\d$/.test(mine()[0]?.querySelector('.dlv')?.textContent || ''), 'delivered');
    assert.equal($('#msg').value, 'typed meanwhile', 'text typed while sending is kept');
    assert.equal(w.localStorage.getItem(`kl_draft_claude:abc`), 'typed meanwhile');
    say(sent);
    await emitSessions(ss => ss.find(s => s.id === 'claude:abc').lastPrompt.startsWith('Fix the header'), 'server rescanned');
    await until(() => $$('.log .msg').length === 4, 'message from the transcript');
    assert.equal(mine().length, 1, 'the transcript copy replaces the local one (same text once normalised)');
    assert.match(mine()[0].querySelector('.dlv').textContent, /^Delivered ✓/);

    sendMode = 'offline';
    type($('#msg'), 'second try'); submit($('.composer form'));
    await until(() => /No connection\. Tap Send again: it will not be sent twice\./.test($('.composer .err').textContent), 'error line');
    assert.equal($('#msg').value, 'second try', 'text kept');
    assert.ok(!$$('.msg.you').some(m => /second try/.test(m.textContent)), 'local copy removed');
    assert.equal($('.composer .err').getAttribute('role'), 'alert');
    await back('list');
    $$('.row').find(i => /login/.test(i.textContent)).click();
    await until(() => $('#msg')?.value === 'second try', 'draft back');
    submit($('.composer form'));
    await until(() => ids.length === 3, 'second attempt');
    assert.equal(ids[2], ids[1], 'the same delivery id after leaving and coming back');
    assert.notEqual(ids[1], ids[0]);
    w.__stub = null;
    type($('#msg'), '');
    await back('list');
  });

  await step('all-clear slot; a card arrives over it; an asking session shows once', async () => {
    live('busy');
    await emitSessions(ss => ss.find(s => s.id === 'claude:abc').liveState === 'working', 'session working');
    await until(() => $('.slot.clear'), 'all-clear slot');
    assert.equal($('.slot.clear h2').textContent, 'Nothing needs you');
    assert.equal($('.slot.clear p').textContent, '1 agent running');
    assert.equal($('.slot.clear .kite').dataset.pose, 'idle');
    w.__clock = 1e6;
    const hook = ask('npm test -- --watch=false');
    const card = await until(() => cardFor('npm test -- --watch=false'), 'card on the list');
    assert.ok(card.classList.contains('arriving'), 'card-in animation');
    const slot = $('.slotwrap');
    assert.ok(!slot || slot.classList.contains('leaving'), 'the kite fades out as the card arrives');
    await until(() => !$('.slotwrap'), 'kite gone');
    assert.equal(card.getAttribute('aria-label'), 'Approval: Bash');
    assert.doesNotMatch(card.textContent, /secret/);
    assert.match(card.querySelector('.link').textContent, /^Claude · Fix the login bug/);
    assert.deepEqual([...card.querySelectorAll('.decide button')].map(b => b.textContent), ['Deny', 'Allow']);
    live('waiting');
    await emitSessions(ss => ss.find(s => s.id === 'claude:abc').liveState === 'asking', 'session asking');
    assert.equal($('li[data-id="claude:abc"]'), null, 'the asking session is not also a row');
    assert.ok(texts('.head').includes('Needs you1'));
    step.hook = await hook;
  });

  await step('guard re-arms on re-entry; a refresh that beats the answer keeps the card; Allow → hook; focus on "Allowed ✓"; kite loops; no stale asking row', async () => {
    const hook = step.hook;
    w.__clock = 2e6;
    $('#menu').click(); await until(() => view() === 'settings', 'settings');
    await back('list');
    const card = cardFor('npm test -- --watch=false');
    const allow = card.querySelector('.allow');
    w.__clock = 2e6 + 100;
    allow.click(); // within 400ms of the list coming back: ignored
    await sleep(200);
    assert.equal(hook.reply, '', 'early tap ignored');
    assert.ok(!card.querySelector('.decided') && !allow.disabled);
    w.__stub = async (u, opts, real) => {
      if (opts.method === 'POST' && new URL(u).pathname.startsWith('/api/approvals/')) {
        const res = await real(u, opts);
        await emitApprovals(0); // the refresh arrives before the answer's response
        await sleep(300);
        assert.ok(card.isConnected, 'card kept while its answer is in flight');
        return res;
      }
    };
    w.__clock = 2e6 + 500;
    allow.click();
    await until(() => hook.reply.includes('allow'), 'hook got the answer');
    assert.deepEqual(JSON.parse(hook.reply).hookSpecificOutput.decision, { behavior: 'allow' });
    const done = await until(() => card.querySelector('.decided')?.textContent === 'Allowed ✓' && card.querySelector('.decided'), 'answered row');
    w.__stub = null;
    assert.equal(done.getAttribute('role'), 'status');
    assert.equal(done.querySelector('.tick').textContent, '✓', 'the tick comes from the mono font');
    assert.equal(doc.activeElement, done, 'focus moves to the status row');
    hook.sock.destroy();
    await until(() => !card.isConnected, 'card gone', 4000);
    const k = await until(() => $('.slot.clear .kite'), 'all-clear kite');
    assert.ok(k.classList.contains('loop') && k.classList.contains('cheer'), 'one loop after the last Allow');
    assert.equal($('.needs-area li[data-id="claude:abc"]'), null, 'the answered session is not an asking row while the list is stale');
    assert.equal($('.rows li[data-id="claude:abc"] .pill').textContent, 'Working', 'it shows as running');
    assert.ok($('.needs-area .head').hidden);
    await until(() => !k.classList.contains('loop'), 'loop over', 2000);
    assert.equal(k.dataset.pose, 'idle');
  });

  await step('two cards: the first withdrawn at the desk leaves and re-arms the second; failed answer shows an alert; Deny with a reason reaches the hook', async () => {
    w.__clock = 3e6;
    const first = await ask('rm -rf dist');
    const second = await ask('npm run build');
    const a = await until(() => cardFor('rm -rf dist'), 'first card');
    const b = await until(() => cardFor('npm run build'), 'second card');
    assert.equal(a.nextElementSibling, b, 'oldest first');
    w.__clock = 3e6 + 1000;
    first.sock.destroy(); // the desk answered: the approval is withdrawn
    await emitApprovals(1);
    await until(() => a.classList.contains('leaving') || !a.isConnected, 'first card leaving');
    await until(() => !a.isConnected, 'first card gone');
    b.querySelector('.deny').click(); // moved up 0ms ago (the clock did not move): ignored
    await sleep(200);
    assert.equal(second.reply, '');
    w.__clock = 3e6 + 2000;
    w.__stub = async (u, opts) => {
      if (opts.method === 'POST' && new URL(u).pathname.startsWith('/api/approvals/')) return json({ error: 'Something went wrong (test)' }, 500);
    };
    b.querySelector('.deny').click();
    await until(() => b.querySelector('.err').textContent === 'Something went wrong (test)', 'alert');
    assert.equal(b.querySelector('.err').getAttribute('role'), 'alert');
    assert.ok(!b.querySelector('.deny').disabled && !b.querySelector('.allow').disabled, 'buttons come back');
    w.__stub = null;
    type(b.querySelector('.field'), 'not now');
    b.querySelector('.deny').click();
    await until(() => second.reply.includes('deny'), 'hook got the answer');
    assert.deepEqual(JSON.parse(second.reply).hookSpecificOutput.decision, { behavior: 'deny', message: 'not now' });
    await until(() => b.querySelector('.decided')?.textContent === 'Denied', 'Denied');
    second.sock.destroy();
    await until(() => !b.isConnected, 'card gone', 4000);
    const k = await until(() => $('.slot.clear .kite'), 'all-clear kite');
    assert.ok(!k.classList.contains('loop'), 'no loop after a Deny');
  });

  await step('a card answered in the conversation keeps its reason through a Screen visit and does not come back on the list', async () => {
    w.__clock = 4e6;
    const hook = await ask('make deploy');
    const listCard = await until(() => cardFor('make deploy'), 'card on the list');
    listCard.querySelector('.link').click();
    const card = await until(() => view() === 'detail' && $('.fill .card'), 'card in the conversation');
    assert.equal(card.querySelector('.say').textContent, 'Claude Code is waiting for your answer.');
    assert.match($('.metaline').textContent, /Needs you/);
    type(card.querySelector('.field'), 'carry over');
    w.history.pushState({ s: 'claude:abc', screen: 1 }, '', `/?s=${ABC}&screen`);
    w.dispatchEvent(new w.PopStateEvent('popstate', { state: w.history.state }));
    await until(() => view() === 'screen', 'screen view');
    assert.equal($('.card'), null, 'no approval card in the Screen view');
    await back('detail');
    const again = $('.fill .card');
    assert.equal(again.querySelector('.field').value, 'carry over', 'reason kept across the Screen visit');
    w.__clock = 4e6 + 1000;
    again.querySelector('.allow').click();
    await until(() => hook.reply.includes('allow'), 'hook got the answer');
    await back('list');
    assert.equal($$('.needs-area .card').length, 0, 'the answered card does not flash back on the list');
    hook.sock.destroy();
  });

  await step('a typed deny reason survives an event stream restart', async () => {
    w.__clock = 5e6;
    const hook = await ask('npm publish');
    const card = await until(() => cardFor('npm publish'), 'card');
    type(card.querySelector('.field'), 'keep me');
    await restartStream();
    await sleep(300);
    assert.ok(card.isConnected, 'same card element');
    assert.equal(card.querySelector('.field').value, 'keep me');
    hook.sock.destroy();
    await emitApprovals(0);
    await until(() => !card.isConnected, 'card gone');
  });

  await step('reduced motion: no arriving/leaving/loop classes, the guard still applies', async () => {
    const main = dom;
    use(await open(`${BASE}/`, { reduce: true }));
    await until(() => view() === 'list', 'list');
    w.__clock = 6e6;
    const hook = await ask('npm audit fix');
    const card = await until(() => cardFor('npm audit fix'), 'card');
    assert.ok(!card.classList.contains('arriving'));
    card.querySelector('.allow').click();
    await sleep(200);
    assert.equal(hook.reply, '', 'early tap ignored');
    w.__clock = 6e6 + 1000;
    let sawLeaving = false;
    const watch = setInterval(() => { if (card.classList.contains('leaving')) sawLeaving = true; }, 10);
    card.querySelector('.allow').click();
    await until(() => hook.reply.includes('allow'), 'hook got the answer');
    await until(() => !card.isConnected, 'card gone', 4000);
    clearInterval(watch);
    assert.ok(!sawLeaving, 'removed without a fade');
    const k = await until(() => $('.slot.clear .kite'), 'kite');
    assert.ok(!k.classList.contains('loop') && !k.classList.contains('cheer'));
    assert.equal(k.dataset.pose, 'idle');
    hook.sock.destroy();
    dom.window.close();
    use(main);
  });

  await step('Screen view: own route, figure bar, read errors in place, keys in order', async () => {
    say('one more thing'); // new session data: the answered session counts as asking again
    await emitSessions(ss => ss.find(s => s.id === 'claude:abc').lastPrompt === 'one more thing', 'server rescanned');
    const row = await until(() => $('.needs-area li[data-id="claude:abc"]'), 'asking row without a card');
    assert.equal(row.querySelector('.pill').textContent, 'Needs you');
    assert.equal(row.querySelector('.act').textContent, 'Open screen');
    row.querySelector('.row').click();
    await until(() => view() === 'screen', 'screen view');
    assert.equal(w.location.search, `?s=${ABC}&screen`);
    assert.equal($('#backlabel').textContent, 'Session');
    assert.equal($$('h1').length, 1);
    assert.match($('.figbar').textContent, /updates every 1\.5 s$/);
    await until(() => $('main > .err')?.textContent, 'read error in place');
    w.__stub = async u => {
      if (new URL(u).pathname === `/api/sessions/${ABC}/screen`) return json({ kind: 'tmux', keys: true, text: 'Run the tests?\n❯ 1. Yes\n  2. No' });
    };
    const keys = await until(() => $('.keys'), 'key block', 5000);
    assert.equal(keys.getAttribute('role'), 'group');
    assert.equal(keys.getAttribute('aria-label'), 'Keys');
    assert.deepEqual([...keys.querySelectorAll('.key')].map(b => b.getAttribute('aria-label') || b.textContent), ['1', '2', '3', 'Up', 'Esc', 'Tab', 'Enter', 'Down']);
    assert.match($('pre.term').textContent, /1\. Yes/);
    assert.equal($('pre.term').getAttribute('aria-label'), 'Terminal screen');
    assert.equal($('.figbar').firstChild.textContent, 'terminal · tmux');
    assert.equal($('main > .err').textContent, '', 'error cleared');
    w.__stub = async u => {
      if (new URL(u).pathname === `/api/sessions/${ABC}/screen`) return json({ kind: 'Terminal', keys: false, text: 'ready' });
    };
    await until(() => $('.nokeys'), 'no-keys sentence', 5000);
    assert.equal($('.nokeys').textContent, 'Terminal: whole messages only (no single keys).');
    w.__stub = null;
    await back('detail');
    assert.equal(w.location.search, `?s=${ABC}`);
    await back('list');
    fs.rmSync(liveRecord);
    await emitSessions(ss => ss.find(s => s.id === 'claude:abc').liveState === 'history', 'session no longer live');
  });

  await step('settings: devices, notifications not available in this browser (no dead control), offline errors in place; sign out → sign in → Open sessions lands on the list', async () => {
    $('#menu').click();
    await until(() => /this phone/.test($('.set')?.textContent || ''), 'devices');
    assert.deepEqual(texts('h1'), ['Settings']);
    assert.match($('.set li').textContent, /Approved, seen now · /);
    await until(() => /can't show notifications/.test($('.notif')?.textContent || ''), 'push state');
    assert.equal($('.notif').textContent, "Push notificationsThis browser can't show notifications from Kiteline.");
    assert.equal($('.notif button'), null, 'no control where push cannot work');
    assert.doesNotMatch($('main').textContent, /Coming soon/);
    assert.equal($$('.notif input[type=checkbox], .notif [role=switch]').length, 0, 'no notification switches');
    assert.equal($('.desk').textContent, '$ kl devices revoke <id>');
    assert.deepEqual(texts('.head').map(t => t.replace(/\d+$/, '')), ['Devices', 'Changes', 'Notifications', 'Home screen', 'About']);
    assert.doesNotMatch($('main').textContent, /\[object|null|undefined/);
    w.__stub = async u => { const p = new URL(u).pathname; if (p === '/api/devices' || p === '/api/auth/logout') throw new TypeError('offline'); };
    await back('list');
    $('#menu').click();
    await until(() => $('.load-err'), 'devices error');
    assert.equal(view(), 'settings');
    assert.deepEqual(texts('h1'), ['Settings']);
    $('.signout').click();
    await until(() => $('.signout-err').textContent, 'sign-out error');
    assert.equal(view(), 'settings');
    w.__stub = null;
    w.localStorage.setItem('kl_draft_claude:abc', 'old draft');
    $('.signout').click();
    await until(() => $('#pw'), 'sign-in again');
    assert.equal(w.location.search, '');
    assert.equal(Object.keys(w.localStorage).filter(k => k.startsWith('kl_draft_')).length, 0, 'drafts removed');
    assert.match(execFileSync(KL, ['devices'], { env }).toString(), /No devices yet/);
    $('#pw').value = 'correct horse'; submit($('form'));
    const cmd = await until(() => view() === 'pending' && $('.desk')?.textContent, 'approve command');
    execFileSync(KL, ['devices', 'approve', cmd.split(' ').pop()], { env });
    await until(() => view() === 'paired', 'paired screen', 10000);
    $$('button').find(b => b.textContent === 'Open sessions').click();
    await until(() => view() === 'list', 'list');
    assert.equal(w.location.search, '', 'not back on Settings');
    assert.ok(visible($('.older')) && $('.tools').hidden, 'list state reset');
  });

  await step('auth status failing (502, not JSON) is "offline", not "set a password"', async () => {
    const main = dom;
    use(await open(`${BASE}/`, { stub: async u => (new URL(u).pathname === '/api/auth/status' ? new Response('<h1>Bad gateway</h1>', { status: 502 }) : null) }));
    await until(() => $('#conn').textContent === 'Offline, retrying', 'offline');
    assert.equal($$('h1').length, 0, 'no screen shown');
    w.__stub = null;
    await until(() => view() === 'list', 'recovers by itself', 8000);
    dom.window.close();
    use(main);
  });

  await step('pairing link signs in without the password, once, via the paired screen', async () => {
    const out = execFileSync(KL, ['pair', '--url', BASE], { env }).toString();
    const link = out.match(/http:\/\/127\.0\.0\.1:\d+\/#pair=[\w-]+/)[0];
    jar = new CookieJar();
    use(await open(link));
    await until(() => view() === 'paired', 'paired screen', 8000);
    assert.equal(w.location.hash, '', 'code removed from the address bar');
    $$('button').find(b => b.textContent === 'Open sessions').click();
    await until(() => view() === 'list' && visible($('.older')), 'list');
    // Same link again in a fresh browser: code already used → password form with a reason.
    const keep = jar;
    jar = new CookieJar();
    const again = await open(link); const d2 = again.window.document;
    await until(() => d2.querySelector('#pw'), 'password form');
    assert.match(d2.querySelector('.err').textContent, /already used|expired/);
    again.window.close();
    jar = keep;
  });

  await step('no SSE events (tunnel buffering) → polling still updates the conversation', async () => {
    // This page's EventSource stub never emits; after 6 s the app must poll.
    $('.older').click();
    await until(() => $$('.row').length === HISTORY + 2, 'rows');
    $$('.row').find(i => /login/.test(i.textContent)).click();
    await until(() => $$('.log .msg').length > 4, 'messages');
    say('polled update arrives');
    await until(() => /polled update arrives/.test($('.log').textContent), 'polled update', 20000);
  });

  await step('direct links: /?s=<id>, /?s=<id>&screen and /?settings, with Back and browser history', async () => {
    const main = dom;
    use(await open(`${BASE}/?s=${ABC}`));
    await until(() => view() === 'detail' && $$('.log .msg').length, 'conversation');
    await back('list');
    assert.equal(w.location.search, '');
    $('#menu').click(); await until(() => view() === 'settings', 'settings');
    w.history.back();
    await until(() => view() === 'list', 'popstate back to the list');
    w.history.forward();
    await until(() => view() === 'settings' && $('.notif'), 'popstate forward to settings'); // loaded, so closing the window leaves nothing in flight
    dom.window.close();
    use(await open(`${BASE}/?s=${ABC}&screen`));
    await until(() => view() === 'screen', 'screen');
    await back('detail');
    assert.equal(w.location.search, `?s=${ABC}`);
    await back('list');
    dom.window.close();
    use(await open(`${BASE}/?settings`));
    await until(() => view() === 'settings' && $('.set'), 'settings');
    await back('list');
    dom.window.close();
    use(main);
  });

  const pushState = async () => (await (await w.fetch('/api/push')).json());
  const pushText = () => $('.notif')?.textContent || '';
  const button = label => $$('.notif button').find(b => b.textContent === label);

  await step('notifications: Off → Turn on asks for permission from the tap, subscribes with the server key, PUTs; privacy line', async () => {
    const main = dom;
    const o = {};
    use(await open(`${BASE}/?settings`, { push: o }));
    await until(() => button('Turn on'), 'Off state');
    assert.match(pushText(), /Get a notification when an agent needs you or finishes, even with the app closed\./);
    assert.equal($('.notif .set-note.above').textContent, 'Opened on this computer: notifications reach this browser only.', 'what this address means for notifications');
    assert.equal($('.notif .set-note:not(.above)').textContent, "Notifications travel through your browser's push service (Google, Apple or Mozilla), encrypted: it can see when one arrives, not what it says. They show the agent and the session title, which is the start of your first message.");
    assert.equal(o.asked, 0, 'no permission prompt until the tap');
    button('Turn on').click();
    await until(() => /On for this phone\./.test(pushText()), 'On state');
    assert.equal(o.asked, 1);
    const st = await pushState();
    assert.equal(o.key, st.publicKey, 'subscribed with the server key');
    assert.equal(st.subscribed, true);
    assert.equal(st.endpointHash, crypto.createHash('sha256').update(o.current.endpoint).digest('hex').slice(0, 16));
    step.push = { o, main };
  });

  await step('notifications: test button → server → push service; Show/Hide the command; finished on/off; all PUT to the server', async () => {
    const { o } = step.push;
    const before = pushMock.got;
    button('Send test notification').click();
    await until(() => $('.notif .set-msg')?.textContent, 'test result');
    assert.equal($('.notif .set-msg').textContent, 'Sent to the push service. It should arrive in a few seconds.');
    assert.equal(pushMock.got, before + 1, 'the push service got it');
    assert.match(pushText(), /Hidden: only the agent and the session title\./);
    button('Show').click();
    await until(() => /Shown: the tool and the command too, also on the lock screen\./.test(pushText()), 'shown');
    assert.equal((await pushState()).showDetails, true);
    assert.ok(button('Hide'));
    assert.match(pushText(), /When an agent finishesOn/);
    $$('.notif button.btn.line').find(b => b.textContent === 'Turn off').click();
    await until(() => /When an agent finishesOff/.test(pushText()), 'finished off');
    assert.equal((await pushState()).finished, false);
    assert.equal($$('.notif [role=switch], .notif input[type=checkbox]').length, 0, 'buttons, not switches');
    // A failing push service: the reason shows in place, and "On" says the last one failed.
    pushMock.status = 400;
    await sleep(5100); // one test per 5 s
    button('Send test notification').click();
    await until(() => $('.notif .err')?.textContent, 'test error');
    assert.equal($('.notif .err').getAttribute('role'), 'alert');
    assert.match($('.notif .err').textContent, /^Not sent: the push service refused the message\.$/);
    pushMock.status = 201;
    $('#back').click(); await until(() => view() === 'list', 'list');
    $('#menu').click();
    await until(() => /Last notification failed: the push service refused the message\./.test(pushText()), 'last failure shown');
    assert.equal(o.unsubscribed, 0);
  });

  await step('notifications: Turn off unsubscribes in the browser and DELETEs; a tapped notification routes; opening a session closes its notifications', async () => {
    const { o } = step.push;
    $$('.notif button').find(b => b.textContent === 'Turn off notifications').click();
    await until(() => /even with the app closed/.test(pushText()), 'Off again');
    assert.equal(o.unsubscribed, 1);
    assert.equal((await pushState()).subscribed, false);
    o.sw.message({ data: { type: 'open', sessionId: 'claude:abc' } });
    await until(() => view() === 'detail' && w.location.search === `?s=${ABC}`, 'routed to the session');
    await until(() => o.closed.includes('s:claude:abc'), 'its notifications closed');
    await until(() => $$('.log .msg').length, 'conversation loaded'); // nothing in flight when the window closes
    dom.window.close();
  });

  await step('notifications: blocked, dismissed prompt, iPhone outside the Home Screen app, no service worker, server error with retry', async () => {
    let o = { answer: 'denied' };
    use(await open(`${BASE}/?settings`, { push: o }));
    await until(() => button('Turn on'), 'Off');
    button('Turn on').click();
    await until(() => /blocked/.test(pushText()), 'Blocked');
    assert.equal($('.notif').textContent, "Push notificationsNotifications are blocked for this site. Allow them in the browser's site settings, then come back.");
    dom.window.close();
    o = { answer: 'default' };
    use(await open(`${BASE}/?settings`, { push: o }));
    await until(() => button('Turn on'), 'Off');
    button('Turn on').click();
    await until(() => o.asked === 1 && button('Turn on') && !button('Turn on').disabled, 'still Off');
    assert.equal(o.subscribed, 0);
    dom.window.close();
    const iphone = 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.7 Mobile/15E148 Safari/604.1';
    use(await open(`${BASE}/?settings`, { ua: iphone }));
    await until(() => /Home Screen app/.test(pushText()), 'iPhone state');
    assert.equal($('.notif').textContent, 'Push notificationsOn iPhone, notifications work only in the Home Screen app. Share → Add to Home Screen, open Kiteline from there and sign in again, then turn them on here.');
    assert.ok(!texts('.head').includes('Home screen'), 'no second Add to Home screen row');
    dom.window.close();
    use(await open(`${BASE}/?settings`, { push: { noWorker: true } }));
    await until(() => /trusted HTTPS/.test(pushText()), 'no worker');
    assert.equal($('.notif').textContent, 'Push notificationsNotifications need a trusted HTTPS address (Tailscale or a tunnel).');
    dom.window.close();
    let fail = true;
    use(await open(`${BASE}/?settings`, { push: {}, stub: async u => (fail && new URL(u).pathname === '/api/push' ? json({ error: 'boom' }, 500) : null) }));
    await until(() => button('Try again'), 'error state');
    assert.match(pushText(), /Couldn't check notifications\. Try again\./);
    fail = false;
    button('Try again').click();
    await until(() => button('Turn on'), 'recovered');
    dom.window.close();
  });

  await step('notifications: self-heal on boot PUTs a subscription the server lost; a dropped one (410) is replaced by a new one, never put back', async () => {
    const mw = step.push.main.window; // still open: server calls go through it while the test windows come and go
    const pushState = async () => (await (await mw.fetch('/api/push')).json());
    let o = {};
    use(await open(`${BASE}/?settings`, { push: o }));
    await until(() => button('Turn on'), 'Off');
    button('Turn on').click();
    await until(() => /On for this phone\./.test(pushText()), 'On');
    const kept = { endpoint: o.current.endpoint, key: o.current.options.applicationServerKey };
    dom.window.close();
    // The server lost it (here: removed by hand), the browser still has it: boot puts it back.
    await mw.fetch('/api/push/subscription', { method: 'DELETE' });
    o = { permission: 'granted', existing: kept };
    use(await open(`${BASE}/?settings`, { push: o }));
    await until(async () => (await pushState()).subscribed, 'healed');
    assert.equal(o.subscribed, 0, 'same subscription, no new one');
    const firstHash = (await pushState()).endpointHash;
    await until(() => button('Send test notification'), 'On');
    // The push service says it is gone (410) on a test: the server drops it and refuses it again; the app asks the
    // browser for a new subscription and shows On with why.
    pushMock.status = 410;
    await sleep(5100);
    button('Send test notification').click();
    await until(() => /dropped this subscription/.test(pushText()), 'gone explained');
    pushMock.status = 201;
    assert.match(pushText(), /On for this phone\./);
    assert.equal(o.unsubscribed, 1, 'the dead one dropped in the browser');
    assert.equal(o.subscribed, 1, 'a new one made');
    const st = await pushState();
    assert.equal(st.subscribed, true);
    assert.notEqual(st.endpointHash, firstHash, 'never the dropped endpoint');
    const put = await mw.fetch('/api/push/subscription', { method: 'PUT', body: JSON.stringify({ endpoint: kept.endpoint, keys: { p256dh: P256DH, auth: AUTH } }) });
    assert.equal(put.status, 409, 'the dropped endpoint is refused');
    dom.window.close();
    use(step.push.main);
  });

  await step('a notification for a session the list does not show still puts its card in front: /?s=<id> shows the card, Allow works', async () => {
    const main = dom;
    w.__clock = null;
    const hook = await ask('npm run e2e', 'ghost');
    use(await open(`${BASE}/?s=claude%3Aghost`));
    const card = await until(() => view() === 'detail' && $('.fill .card'), 'card in the conversation view', 8000);
    await until(() => /This session is no longer listed\./.test($('.log').textContent), 'the note: not in the list'); // the card comes first
    assert.equal(card.querySelector('.cap pre code').textContent, 'npm run e2e');
    await sleep(500); // the 400 ms guard
    card.querySelector('.allow').click();
    await until(() => hook.reply.includes('allow'), 'hook got the answer');
    await until(() => card.querySelector('.decided')?.textContent === 'Allowed ✓', 'answered');
    hook.sock.destroy();
    await until(() => !card.isConnected, 'card gone', 4000);
    dom.window.close();
    use(main);
  });

  // New session sheet. /api/folders and POST /api/sessions are stubbed (what is installed depends on the machine;
  // tests/e2e/new-session.sh starts a real fake agent); the conversation that opens is the fixture's.
  const FOLDERS = { agents: [{ id: 'claude', name: 'Claude Code' }, { id: 'codex', name: 'Codex' }],
    folders: [{ path: '/work/app', label: '/work/app' }, { path: '/work/api', label: '/work/api' }] };
  function newStub(o) {
    o.posts = [];
    return async (u, opts, real) => {
      const p = new URL(u).pathname;
      if (p === '/api/folders') return json(o.folders || FOLDERS);
      if (p === '/api/sessions' && opts.method === 'POST') { o.posts.push(JSON.parse(opts.body)); await sleep(o.delay || 50); return json(o.reply.body, o.reply.status); }
      if (o.typeable && p === `/api/sessions/${ABC}` && (!opts.method || opts.method === 'GET')) {
        const b = await (await real(u, opts)).json();
        if (b.same) return json(b);
        b.terminal = { kind: 'tmux', canType: true, keys: true };
        b.session.liveState = 'open';
        return json(b);
      }
    };
  }

  await step('new session: button on the list → sheet with installed agents, recent folders, labelled fields; Back returns', async () => {
    const main = dom;
    const o = { reply: { status: 201, body: {} } };
    use(await open(`${BASE}/`, { stub: newStub(o) }));
    const btn = await until(() => view() === 'list' && $('#new'), 'New session button');
    assert.equal(btn.textContent, 'New session');
    assert.equal(btn.querySelector('svg').getAttribute('aria-hidden'), 'true');
    btn.click();
    await until(() => view() === 'new' && $('#nf-folder'), 'sheet');
    assert.equal(w.location.search, '?new');
    assert.deepEqual(texts('h1'), ['New session']);
    assert.ok(!$('#back').hidden && $('#backlabel').textContent === 'Sessions' && $('#menu').hidden);
    assert.deepEqual(texts('.nf .chip'), ['Claude Code', 'Codex']);
    assert.deepEqual($$('.nf .chip').map(c => c.getAttribute('aria-pressed')), ['true', 'false'], 'first installed agent chosen');
    assert.equal($('.nf .chips').getAttribute('role'), 'group');
    assert.equal(doc.getElementById($('.nf .chips').getAttribute('aria-labelledby')).textContent, 'Agent');
    assert.equal($('label[for=nf-folder]').textContent, 'Folder');
    assert.equal($('label[for=nf-prompt]').textContent, 'First message (optional)');
    assert.equal($('#nf-folder').value, '/work/app', 'most recent folder filled in');
    assert.deepEqual(texts('.pick'), ['/work/app', '/work/api']);
    assert.deepEqual($$('.pick').map(b => b.getAttribute('aria-pressed')), ['true', 'false']);
    $$('.pick')[1].click();
    assert.equal($('#nf-folder').value, '/work/api');
    assert.deepEqual($$('.pick').map(b => b.getAttribute('aria-pressed')), ['false', 'true']);
    type($('#nf-folder'), '~/elsewhere');
    assert.deepEqual($$('.pick').map(b => b.getAttribute('aria-pressed')), ['false', 'false'], 'typed path: no recent folder marked');
    for (const el of [...$$('.nf .chip'), ...$$('.pick'), $('.newform button[type=submit]')]) assert.equal(el.tagName, 'BUTTON');
    await back('list');
    assert.equal(w.location.search, '');
    dom.window.close();
    use(main);
  });

  await step('new session: Start posts agent, folder and first message, then opens the session; Back goes to the list, not the sheet', async () => {
    const main = dom;
    const o = { reply: { status: 201, body: { id: 'claude:abc', tmux: 'kl-new-claude-1a2b3c', attach: 'tmux attach -t kl-new-claude-1a2b3c', prompt: { status: 'delivered' } } } };
    use(await open(`${BASE}/?new`, { stub: newStub(o) }));
    await until(() => view() === 'new' && $('#nf-folder'), 'sheet from a direct link');
    $$('.nf .chip').find(c => c.textContent === 'Codex').click();
    assert.deepEqual($$('.nf .chip').map(c => c.getAttribute('aria-pressed')), ['false', 'true']);
    type($('#nf-folder'), '  ~/proj  ');
    $('#nf-prompt').value = 'Add a README';
    submit($('.newform'));
    await until(() => $('.nf-status').textContent === 'Starting Codex…', 'starting status');
    assert.ok($('.newform button[type=submit]').disabled, 'no double start');
    await until(() => view() === 'detail', 'conversation opens');
    assert.deepEqual(o.posts.map(({ startId, ...p }) => p), [{ agent: 'codex', folder: '~/proj', prompt: 'Add a README' }]);
    assert.match(o.posts[0].startId, /^[\w-]{8,64}$/, 'a start id, so a repeat never starts twice');
    assert.equal(w.location.search, `?s=${ABC}`);
    await until(() => $$('.log .msg').length, 'messages');
    // Without a first message, nothing is sent for it.
    $('#back').click();
    await until(() => view() === 'list', 'back to the list');
    assert.equal(w.location.search, '');
    $('#new').click();
    await until(() => view() === 'new' && $('#nf-folder'), 'sheet again');
    submit($('.newform'));
    await until(() => view() === 'detail' && $$('.log .msg').length, 'opened');
    const { startId, ...second } = o.posts[1];
    assert.deepEqual(second, { agent: 'claude', folder: '/work/app' });
    assert.notEqual(startId, o.posts[0].startId, 'another start, another id');
    await sleep(200); // the list refresh after a start, so closing the window leaves nothing in flight
    dom.window.close();
    use(main);
  });

  await step('new session: refusals shown in place and Start works again; a first message that did not go in waits in the composer', async () => {
    const main = dom;
    const o = { reply: { status: 403, body: { error: 'Kiteline only starts agents in folders inside your home folder.', code: 'folder_refused' } }, typeable: true };
    use(await open(`${BASE}/?new`, { stub: newStub(o) }));
    await until(() => view() === 'new' && $('#nf-folder'), 'sheet');
    type($('#nf-folder'), '');
    submit($('.newform'));
    assert.equal($('.newform .err').textContent, 'Choose a folder.');
    assert.equal(o.posts.length, 0, 'nothing posted without a folder');
    assert.equal($('#nf-folder').getAttribute('aria-invalid'), 'true');
    type($('#nf-folder'), '/etc');
    assert.equal($('#nf-folder').getAttribute('aria-invalid'), null, 'editing clears the error state');
    $('#nf-prompt').focus();
    submit($('.newform'));
    await until(() => /home folder/.test($('.newform .err').textContent), 'refusal shown');
    assert.equal($('.newform .err').getAttribute('role'), 'alert');
    assert.equal($('#nf-folder').getAttribute('aria-invalid'), 'true', 'folder marked invalid');
    assert.equal($('#nf-folder').getAttribute('aria-describedby'), 'nf-folder-hint nf-err', 'and described by the error');
    assert.equal(doc.activeElement, $('#nf-folder'), 'focus goes to the folder');
    assert.equal(view(), 'new');
    assert.ok(!$('.newform button[type=submit]').disabled, 'Start enabled again');
    assert.equal($('#nf-folder').value, '/etc', 'what was typed stays');
    o.reply = { status: 201, body: { id: 'claude:abc', tmux: 't', attach: 'a', prompt: { error: "Can't see the agent's input line.", code: 'no_prompt' } } };
    $('#nf-prompt').value = 'Fix the flaky test';
    submit($('.newform'));
    let ta = await until(() => view() === 'detail' && $('#msg'), 'composer');
    assert.equal(ta.value, 'Fix the flaky test', 'the first message waits in the composer');
    const NOTE = "Started. The first message was not sent: Can't see the agent's input line.";
    assert.equal($('.composer .err').textContent, NOTE);
    // The note stays (leaving and coming back) until the message is edited or sent.
    $$('.composer .textbtn').find(b => b.textContent === 'Screen').click();
    await until(() => view() === 'screen', 'screen view');
    await back('detail');
    ta = await until(() => view() === 'detail' && $('#msg'), 'composer again');
    assert.equal($('.composer .err').textContent, NOTE, 'note still there');
    type(ta, 'Fix the flaky test, please');
    assert.equal($('.composer .err').textContent, '', 'editing clears it');
    assert.equal(w.localStorage.getItem('kl_note_claude:abc'), null);
    w.localStorage.removeItem(`kl_draft_claude:abc`);
    await sleep(200);
    dom.window.close();
    use(main);
  });

  await step('new session: the first message outcome comes on the event stream; a draft already there is kept', async () => {
    const main = dom;
    const o = { reply: { status: 201, body: { id: 'claude:abc', tmux: 't', attach: 'a', startId: 'x', prompt: { status: 'pending' } } }, typeable: true };
    use(await open(`${BASE}/?new`, { stub: newStub(o) }));
    await until(() => view() === 'new' && $('#nf-folder'), 'sheet');
    w.localStorage.setItem('kl_draft_claude:abc', 'my own draft');
    $('#nf-prompt').value = 'Explain the build';
    submit($('.newform'));
    const ta = await until(() => view() === 'detail' && $('#msg'), 'conversation');
    assert.equal(ta.value, 'my own draft');
    assert.equal($('.composer .err').textContent, '', 'nothing to say while it is on its way');
    const startId = o.posts[0].startId;
    w.__es.emit('start', JSON.stringify({ startId: 'someone-elses-start', id: 'claude:abc', prompt: { error: 'not this one', code: 'x' } }));
    assert.equal($('.composer .err').textContent, '', "another start's outcome is ignored");
    w.__es.emit('start', JSON.stringify({ startId, id: 'claude:abc', prompt: { error: 'The agent is showing a question with numbered choices. Answer it on the Screen view, then send your message.', code: 'needs_answer' } }));
    assert.equal($('.composer .err').textContent, 'Started. The first message was not sent: The agent is showing a question with numbered choices. Answer it on the Screen view, then send your message.');
    assert.equal(ta.value, 'my own draft', 'a draft already there is never overwritten');
    w.localStorage.removeItem('kl_draft_claude:abc');
    w.localStorage.removeItem('kl_note_claude:abc');
    await sleep(200);
    dom.window.close();
    use(main);
  });

  await step('new session: a slow start says you can leave; leaving keeps the result (a toast opens it)', async () => {
    const main = dom;
    const o = { delay: 11000, typeable: true, reply: { status: 201, body: { id: 'claude:abc', tmux: 't', attach: 'a', startId: 'x', prompt: { error: 'Something is already in the input.', code: 'desk_typing' } } } };
    use(await open(`${BASE}/`, { stub: newStub(o) }));
    (await until(() => view() === 'list' && $('#new'), 'list')).click();
    await until(() => view() === 'new' && $('#nf-folder'), 'sheet');
    $('#nf-prompt').value = 'Tidy the imports';
    submit($('.newform'));
    await until(() => $('.nf-status').textContent === 'Still starting… You can leave this page: the session will appear in the list.', 'still starting', 12000);
    await back('list');
    const t = await until(() => visible($('#toast')) && /not sent/.test($('#toast').textContent) && $('#toast'), 'toast', 5000);
    assert.equal(t.getAttribute('role'), 'status');
    assert.equal(t.querySelector('span').textContent, 'Claude Code: the first message was not sent. It is waiting in the session.');
    assert.equal(view(), 'list', 'stays where the person is');
    assert.equal(w.localStorage.getItem('kl_draft_claude:abc'), 'Tidy the imports', 'the message is kept for the composer');
    [...t.querySelectorAll('button')].find(b => b.textContent === 'Open').click();
    await until(() => view() === 'detail' && $('#msg'), 'opened from the toast');
    assert.equal($('#msg').value, 'Tidy the imports');
    assert.equal($('.composer .err').textContent, 'Started. The first message was not sent: Something is already in the input.');
    assert.ok(!visible($('#toast')), 'toast closed');
    w.localStorage.removeItem('kl_draft_claude:abc');
    w.localStorage.removeItem('kl_note_claude:abc');
    await sleep(200);
    dom.window.close();
    use(main);
  });

  await step('new session: nothing installed → says so, no Start', async () => {
    const main = dom;
    const o = { folders: { agents: [], folders: [] }, reply: { status: 500, body: {} } };
    use(await open(`${BASE}/?new`, { stub: newStub(o) }));
    await until(() => view() === 'new' && /installed/.test($('main').textContent), 'note');
    assert.equal($('.lede').textContent, 'Neither Claude Code nor Codex is installed on the computer. Install one, then come back.');
    assert.equal($('.newform'), null);
    dom.window.close();
    use(main);
  });

  await step('service worker: always shows a notification; payload → title, body, tag, renotify, url; tap focuses and posts, or opens /?s=<id>', async () => {
    const shown = [], posted = [], opened = [], focused = [], listeners = {}, cache = new Map();
    let windows = [];
    const ctx = {
      URL, Response, JSON, Date, Promise, Uint8Array, atob, encodeURIComponent,
      location: new URL(BASE),
      caches: { open: async () => ({ put: async (k, v) => { cache.set(k, await v.text()); } }), keys: async () => [] },
      fetch: async () => { throw new Error('no network in this test'); },
    };
    ctx.self = {
      location: ctx.location,
      addEventListener: (k, f) => { listeners[k] = f; },
      registration: { showNotification: async (title, options) => { shown.push({ title, options }); } },
      clients: {
        matchAll: async opts => { assert.equal(JSON.stringify(opts), JSON.stringify({ type: 'window', includeUncontrolled: true })); return windows; },
        openWindow: async url => { opened.push(url); },
      },
    };
    vm.createContext(ctx);
    vm.runInContext(fs.readFileSync(path.resolve(import.meta.dirname, '../sw.js'), 'utf8'), ctx);
    const push = async data => {
      let wait;
      listeners.push({ data: { json: () => (typeof data === 'string' ? JSON.parse(data) : data) }, waitUntil: p => { wait = p; } });
      await wait;
      return shown.at(-1);
    };
    const n = await push({ v: 1, kind: 'approval', sessionId: 'claude:abc', agent: 'Claude Code', title: 'Fix flaky checkout test', ts: 5 });
    assert.equal(n.title, 'Claude Code needs you');
    assert.equal(n.options.body, 'Fix flaky checkout test');
    assert.equal(n.options.tag, 's:claude:abc');
    assert.equal(n.options.renotify, true);
    assert.equal(n.options.timestamp, 5);
    assert.equal(n.options.icon, '/icon-192.png');
    assert.equal(JSON.stringify(n.options.data), JSON.stringify({ url: '/?s=claude%3Aabc', sessionId: 'claude:abc' }));
    const d = await push({ v: 1, kind: 'approval', sessionId: 'claude:abc', agent: 'Claude Code', title: 'Fix flaky checkout test', ts: 5, detail: 'Bash: npm test' });
    assert.equal(d.options.body, 'Bash: npm test\nFix flaky checkout test');
    assert.equal((await push({ v: 1, kind: 'asking', sessionId: 'codex:t', agent: 'Codex', title: 'a session', ts: 1 })).title, 'Codex is waiting for you');
    assert.equal((await push({ v: 1, kind: 'finished', sessionId: 'claude:abc', agent: 'Claude Code', title: 'x', ts: 1 })).title, 'Claude Code finished');
    const t = await push({ v: 1, kind: 'test', agent: 'Your agent', title: 'Sent from mac', ts: 1 });
    assert.deepEqual([t.title, t.options.body, t.options.tag], ['Kiteline notifications work', 'Sent from mac', 'test']);
    const g = await push('{not json');
    assert.deepEqual([g.title, g.options.data.url], ['Kiteline', '/'], 'unreadable data still shows a notification');
    assert.equal(shown.length, 6);
    // No window: open one on the session.
    assert.equal(await ctx.openTarget(n.options.data), 'opened');
    assert.deepEqual(opened, ['/?s=claude%3Aabc']);
    await ctx.openTarget({ url: 'https://evil.example/', sessionId: 'claude:abc' });
    await ctx.openTarget({ url: '//evil.example/x' });
    assert.deepEqual(opened, ['/?s=claude%3Aabc', '/?s=claude%3Aabc', '/'], 'only this app, whatever the data says');
    opened.length = 0; opened.push('/?s=claude%3Aabc');
    // A window: focus it, tell it where to go, and keep the target for a page that was frozen.
    windows = [{ url: `${BASE}/`, focus: async () => { focused.push(1); }, postMessage: m => posted.push(m) }];
    let closed = 0, wait;
    listeners.notificationclick({ notification: { data: n.options.data, close: () => { closed++; } }, waitUntil: p => { wait = p; } });
    assert.equal(await wait, 'focused');
    assert.equal(closed, 1);
    assert.equal(focused.length, 1);
    assert.equal(JSON.stringify(posted), JSON.stringify([{ type: 'open', sessionId: 'claude:abc' }]));
    assert.equal(JSON.parse(cache.get('/__kl/open')).sessionId, 'claude:abc');
    // Hostile or broken payloads still show a notification, never a wrong route.
    for (const kind of ['__proto__', 'constructor', 'toString', 'hasOwnProperty']) {
      assert.equal((await push({ v: 1, kind, sessionId: 'claude:abc', agent: 'Claude Code', title: 'x', ts: 1 })).title, 'Claude Code needs you', kind);
    }
    const long = await push({ v: 1, kind: 'approval', sessionId: 'x'.repeat(5000), agent: 'Claude Code', title: 'x', ts: 1 });
    assert.deepEqual([long.options.tag, long.options.data.url], ['kl', '/'], 'an over-long id opens the list');
    const emoji = await push({ v: 1, kind: 'approval', sessionId: 's', agent: 'Claude Code', title: '😀'.repeat(200), ts: 1 });
    assert.equal(emoji.options.body, '😀'.repeat(120), 'cut on code points, no half emoji');
    const thrower = await push({ v: 1, get kind() { throw new Error('boom'); } });
    assert.equal(thrower.title, 'Kiteline', 'a payload that throws gets the generic notification');
    // pushsubscriptionchange: only while this phone has notifications on.
    const calls = [];
    ctx.self.registration.pushManager = { subscribe: async () => { calls.push('subscribe'); return { toJSON: () => ({ endpoint: 'e' }) }; } };
    let serverOn = false;
    ctx.fetch = async (url, opts = {}) => {
      calls.push(`${opts.method || 'GET'} ${url}`);
      return { ok: true, json: async () => ({ subscribed: serverOn, publicKey: 'BAAA' }) };
    };
    const change = async ev => { let wait; listeners.pushsubscriptionchange({ ...ev, waitUntil: p => { wait = p; } }); await wait; };
    await change({});
    assert.deepEqual(calls, ['GET /api/push'], 'turned off: the browser does not turn it back on');
    serverOn = true; calls.length = 0;
    await change({ newSubscription: { toJSON: () => ({ endpoint: 'n' }) } });
    assert.deepEqual(calls, ['GET /api/push', 'PUT /api/push/subscription']);
    calls.length = 0;
    await change({});
    assert.deepEqual(calls, ['GET /api/push', 'subscribe', 'PUT /api/push/subscription']);
    assert.match(fs.readFileSync(path.resolve(import.meta.dirname, '../sw.js'), 'utf8'), /const SHELL = 'kl-shell-v3';/);
  });

  // ---------- Changes view ----------
  const DIFF = 'diff --git a/src/a.rs b/src/a.rs\nindex 1111111..2222222 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -10,3 +10,4 @@ fn main() {\n ctx\n-old line\n+new line\n+  more <b>x</b>\n\\ No newline at end of file\n';
  const changesStub = (sum, calls) => async (u, opts) => {
    const url = new URL(u), p = url.pathname;
    const record = () => { calls.push({ p, body: opts.body ? JSON.parse(opts.body) : null, method: opts.method || 'GET' }); };
    if (p === `/api/sessions/${ABC}/changes`) { record(); return json(sum()); }
    if (p === `/api/sessions/${ABC}/changes/file`) {
      record();
      const f = url.searchParams.get('path');
      if (f === 'img.png') return json({ path: f, status: 'modified', binary: true, diff: 'Binary files a/img.png and b/img.png differ\n' });
      return json({ path: f, status: 'modified', binary: false, diff: DIFF, note: f === 'big.txt' ? 'Large diff: showing the first 3000 of 9000 lines. See the rest on the computer.' : undefined });
    }
    for (const k of ['send', 'commit', 'push']) if (p === `/api/sessions/${ABC}/${k}`) { record(); return calls.reply[k](JSON.parse(opts.body)); }
  };
  const FILES = [
    { path: 'src/a.rs', status: 'modified', staged: false, unstaged: true, added: 2, removed: 1, binary: false },
    { path: 'new.txt', status: 'untracked', staged: false, unstaged: true, added: 1, removed: 0, binary: false },
    { path: 'img.png', status: 'modified', staged: false, unstaged: true, binary: true },
  ];
  const summary = (o = {}) => ({ repo: true, folder: 'app', branch: 'main', detached: false, initial: false, upstream: 'origin/main', ahead: 0, behind: 0, files: FILES, moreFiles: 0, incomplete: false, skipped: 0, mayCommit: false, ...(o.mayCommit ? {} : { allowCommand: 'kl devices allow-commit dev-123' }), ...o });

  await step('changes tab: a folder not on this computer is said plainly; files with +/- counts; tap → diff with line numbers; comment on a line goes to the agent as "In path:line — note"', async () => {
    const main = dom;
    use(await open(`${BASE}/?s=${ABC}`));
    await until(() => view() === 'detail' && $$('.log .msg').length, 'conversation');
    assert.deepEqual(texts('.stabs .stab'), ['Conversation', 'Changes']);
    assert.equal($('.stab[aria-current=page]').textContent, 'Conversation');
    assert.equal($('.stabs').getAttribute('aria-label'), 'Session views');
    $$('.stab')[1].click();
    await until(() => view() === 'changes' && $('.cnote'), 'changes view');
    assert.equal(w.location.search, `?s=${ABC}&changes`);
    assert.equal($('#backlabel').textContent, 'Session');
    assert.equal($('.stab[aria-current=page]').textContent, 'Changes');
    assert.match($('.cnote').textContent, /isn't on this computer/, 'the real server: /work/app does not exist here');
    assert.deepEqual(texts('h1'), [$('h1.otitle').textContent]);

    const calls = []; calls.reply = {};
    w.__stub = changesStub(() => summary({ ahead: 2, behind: 1 }), calls);
    $$('.stab')[0].click();
    await until(() => view() === 'detail', 'conversation tab');
    assert.equal(w.location.search, `?s=${ABC}`);
    $$('.stab')[1].click();
    await until(() => $$('.cfiles li').length === 3, 'files');
    assert.equal($('.cwhere').textContent, 'app · main → origin/main · 2 ahead · 1 behind');
    assert.equal($('.head .n').textContent, '3');
    assert.deepEqual($$('.cfiles li').map(li => [li.querySelector('.cst').textContent, li.querySelector('.cpath').textContent, li.querySelector('.cnum').textContent]),
      [['M', 'src/a.rs', '+2−1'], ['U', 'new.txt', '+1−0'], ['M', 'img.png', 'binary']]);
    assert.equal($('.cnum').getAttribute('aria-label'), '2 added, 1 removed');
    assert.equal($('.cst').getAttribute('aria-label'), 'modified');
    assert.equal($$('.cpick').length, 0, 'no file choice without the permission');
    assert.equal($('#cmsg'), null, 'no commit box without the permission');
    assert.match($('main').textContent, /To commit and push from this phone, allow it on your computer:/);
    assert.equal($('.cbody .desk').textContent, '$ kl devices allow-commit dev-123');
    assert.equal($$('.cwarn').length, 0, 'a complete list has no warning');

    $$('.cfile')[0].click();
    await until(() => $$('.diff button.dl').length === 4, 'diff lines');
    assert.equal(w.location.search, `?s=${ABC}&changes&file=src%2Fa.rs`);
    assert.equal($('#backlabel').textContent, 'Changes');
    assert.equal($('.cwhere').textContent, 'src/a.rs');
    assert.deepEqual($$('.diff button.dl').map(b => [b.className, b.querySelector('.ln').textContent, b.querySelector('.sg').textContent, b.querySelector('.tx').textContent]),
      [['dl ctx', '10', ' ', 'ctx'], ['dl del', '11', '−', 'old line'], ['dl add', '11', '+', 'new line'], ['dl add', '12', '+', '  more <b>x</b>']]);
    assert.equal($('.diff b'), null, 'diff text is never HTML');
    assert.equal($('.dl.hunk').textContent, '@@ -10,3 +10,4 @@ fn main() {');
    assert.equal($('.dl.meta').textContent, 'No newline at end of file');
    assert.equal($$('.diff button.dl')[2].getAttribute('aria-label'), 'Line 11, added: new line. Comment');
    assert.match($('.chint').textContent, /Tap a line/);

    // Comment on an added line → the normal send path, formatted for the agent.
    calls.reply.send = () => json({ status: 'delivered', via: 'tmux' });
    $$('.diff button.dl')[2].click();
    const form = await until(() => $('.ccomment'), 'comment form');
    assert.equal(form.previousSibling.querySelector('button').textContent.includes('new line'), true, 'right under the line');
    assert.equal(form.querySelector('label').textContent, 'Comment on src/a.rs:11');
    assert.equal(doc.activeElement, form.querySelector('textarea'));
    submit(form);
    assert.equal(form.querySelector('.cstatus').textContent, 'Write a note first.');
    form.querySelector('textarea').value = 'rename this to total';
    submit(form);
    await until(() => /Delivered ✓/.test(form.querySelector('.cstatus').textContent), 'delivered');
    const sent = calls.filter(c => c.p.endsWith('/send'));
    assert.equal(sent.length, 1);
    assert.equal(sent[0].body.text, 'In src/a.rs:11 — rename this to total');
    assert.match(sent[0].body.deliveryId, /^[\w-]{8,64}$/);
    assert.equal(form.querySelector('textarea').value, '', 'note cleared once sent');

    // A refusal (someone typing at the desk) shows in place; the same note again keeps its delivery id.
    calls.reply.send = () => json({ error: 'Something is already in the agent’s input at the computer (“wip”). Not typing over it.', code: 'desk_typing' }, 409);
    form.querySelector('button.line').click();
    assert.equal($('.ccomment'), null, 'Cancel closes the form');
    $$('.diff button.dl')[1].click();
    const f2 = await until(() => $('.ccomment'), 'second form');
    assert.equal(f2.querySelector('label').textContent, 'Comment on src/a.rs:11 (removed line)');
    f2.querySelector('textarea').value = 'why remove this?';
    submit(f2);
    await until(() => /Not typing over it/.test(f2.querySelector('.cstatus').textContent), 'refusal shown');
    assert.ok(f2.querySelector('.cstatus').classList.contains('err'));
    submit(f2);
    await until(() => calls.filter(c => c.p.endsWith('/send')).length === 3, 'retry');
    const [, a, b] = calls.filter(c => c.p.endsWith('/send')).map(c => c.body);
    assert.equal(a.text, 'In src/a.rs:11 (removed line) — why remove this?');
    assert.equal(a.deliveryId, b.deliveryId, 'never typed twice');

    await back('changes');
    await until(() => $$('.cfiles li').length === 3, 'files again');
    assert.equal(w.location.search, `?s=${ABC}&changes`);
    $$('.cfile')[2].click();
    await until(() => /Binary file/.test($('main').textContent), 'binary file');
    assert.equal($('.diff'), null);
    w.history.back();
    await until(() => $$('.cfiles li').length === 3, 'files again');

    // A path with spaces or quotes is one quoted token for the agent; one with control characters is refused.
    for (const [file, want] of [['my "odd" file.txt', 'In "my \\"odd\\" file.txt":11 — check'], ['esc\u001b[31m.txt', null]]) {
      await w.openChanges(decodeURIComponent(ABC), true, file);
      await until(() => $$(".diff button.dl").length === 4, `diff of ${file}: ${$("main").textContent} ${w.location.search}`);
      $$('.diff button.dl')[2].click();
      const f = await until(() => $('.ccomment'), 'comment form');
      f.querySelector('textarea').value = 'check';
      const before = calls.filter(c => c.p.endsWith('/send')).length;
      calls.reply.send = () => json({ status: 'delivered', via: 'tmux' });
      submit(f);
      if (want) {
        await until(() => /Delivered/.test(f.querySelector('.cstatus').textContent), 'quoted path delivered');
        assert.equal(calls.filter(c => c.p.endsWith('/send')).at(-1).body.text, want);
      } else {
        assert.match(f.querySelector('.cstatus').textContent, /control characters: comment on it at the computer/);
        assert.equal(calls.filter(c => c.p.endsWith('/send')).length, before, 'nothing sent');
      }
      w.history.back();
      await until(() => $$('.cfiles li').length === 3, 'files again');
    }
    w.history.replaceState(null, '', `/?s=${ABC}&changes&file=big.txt`);
    $('#back').click(); // no history state: back to the conversation
    await until(() => view() === 'detail' && $$('.log .msg').length, 'conversation');
    w.__stub = null;
    dom.window.close();
    use(main);
  });

  await step('commit and push: allowed on the computer only (the phone can turn it off), new files unticked, confirm step names the files, hook output on failure, focus on the outcome, then commit and push', async () => {
    const main = dom;
    use(await open(`${BASE}/?settings`));
    const row = await until(() => $('.set li.mc'), 'setting');
    const me = (await (await w.fetch('/api/devices')).json()).devices.find(d => d.current);
    assert.equal(row.querySelector('.t').textContent, 'May commit and pushOff', 'off by default');
    assert.equal($$('[role=switch]').length, 0, 'no switch the phone could turn on');
    assert.equal(row.querySelector('button'), null);
    assert.match(row.querySelector('.d').textContent, /Allowing it is done on your computer/);
    assert.equal($('.mc-how .desk').textContent, `$ kl devices allow-commit ${me.id}`);
    // The phone can't allow itself.
    const on = await w.fetch('/api/device/permissions', { method: 'PUT', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ mayCommit: true }) });
    assert.equal(on.status, 403);
    assert.match((await on.json()).error, new RegExp(`kl devices allow-commit ${me.id}`));
    execFileSync(KL, ['devices', 'allow-commit', me.id], { env });
    assert.match(execFileSync(KL, ['devices'], { env }).toString(), /may commit and push/);
    dom.window.close();
    use(await open(`${BASE}/?settings`));
    const row2 = await until(() => $('.set li.mc'), 'setting again');
    assert.equal(row2.querySelector('.t').textContent, 'May commit and pushOn');
    assert.match(row2.querySelector('.d').textContent, /confirm; git hooks still run/);
    assert.equal($('.mc-how').textContent, '', 'no command needed while on');
    row2.querySelector('button').click(); // Turn off, from the phone
    await until(() => /Off$/.test($('.set li.mc .t').textContent), 'turned off');
    assert.equal(doc.activeElement, $('.set li.mc .st'), 'focus stays on the setting');
    assert.equal((await (await w.fetch('/api/devices')).json()).devices.find(d => d.current).mayCommit, false, 'stored on the server');
    assert.equal($('.mc-how .desk').textContent, `$ kl devices allow-commit ${me.id}`);
    dom.window.close();

    const calls = []; calls.reply = {};
    let sum = summary({ mayCommit: true, ahead: 1 });
    use(await open(`${BASE}/?s=${ABC}&changes`, { stub: changesStub(() => sum, calls) }));
    await until(() => $$('.cpick').length === 3, 'checkboxes');
    assert.deepEqual($$('.cpick').map(c => c.checked), [true, false, true], 'changed files chosen at first; a new file only when ticked');
    assert.equal($('.cpick').getAttribute('aria-label'), 'Include src/a.rs in the commit');
    const commitBtn = () => $$('.cform .btn').find(b => /^Commit \d/.test(b.textContent));
    assert.equal(commitBtn().textContent, 'Commit 2 files');
    const tick = (i, on) => { const p = $$('.cpick')[i]; p.checked = on; p.dispatchEvent(new w.Event('change')); };
    tick(1, true);
    assert.equal(commitBtn().textContent, 'Commit 3 files');
    tick(2, false);
    assert.equal(commitBtn().textContent, 'Commit 2 files');
    commitBtn().click();
    assert.equal($('.cstatus .err').textContent, 'Write a commit message first.');
    assert.equal($('.cconfirm'), null);
    $('#cmsg').value = 'Fix the total'; $('#cmsg').dispatchEvent(new w.Event('input'));
    commitBtn().click();
    assert.equal($('.cconfirm p').textContent, 'Commit 2 files to main? Hooks run on the computer.');
    assert.deepEqual(texts('.cconfirm-files li'), ['src/a.rs', 'new.txt'], 'the confirm step names the files');
    assert.equal(doc.activeElement.textContent, 'Commit', 'focus on the confirm button');
    $$('.cconfirm button').find(b => b.textContent === 'Cancel').click();
    assert.equal($('.cconfirm'), null);
    assert.equal(calls.filter(c => c.p.endsWith('/commit')).length, 0, 'nothing sent before confirming');

    calls.reply.commit = () => json({ error: 'The commit did not go through (a hook may have stopped it).', code: 'commit_failed', output: 'pre-commit: lint failed in src/a.rs\n' }, 422);
    commitBtn().click();
    // Changing the choice or the message while the confirm step is open does not change what it commits.
    tick(2, true);
    $('#cmsg').value = 'Something else'; $('#cmsg').dispatchEvent(new w.Event('input'));
    $$('.cconfirm button').find(b => b.textContent === 'Commit').click();
    await until(() => $('.cout'), 'hook output');
    assert.equal($('.cout').textContent, 'pre-commit: lint failed in src/a.rs\n');
    assert.match($('.cstatus .err').textContent, /did not go through/);
    const c1 = calls.find(c => c.p.endsWith('/commit')).body;
    assert.deepEqual(c1, { message: 'Fix the total', paths: ['src/a.rs', 'new.txt'], confirm: true });
    assert.deepEqual(c1.paths, ['src/a.rs', 'new.txt'], 'img.png, ticked while confirming, is not committed');
    assert.equal($('#cmsg').value, 'Something else', 'the message stays after a failure');
    assert.deepEqual($$('.cpick').map(c => c.checked), [true, true, true], 'and so does the choice');
    tick(2, false);
    $('#cmsg').value = 'Fix the total'; $('#cmsg').dispatchEvent(new w.Event('input'));
    assert.equal(doc.activeElement, $('.cstatus'), 'focus on the outcome');

    calls.reply.commit = () => { sum = summary({ mayCommit: true, ahead: 2, files: [FILES[2]] }); return json({ ok: true, commit: 'abc1234', subject: 'Fix the total', output: '' }); };
    commitBtn().click();
    $$('.cconfirm button').find(b => b.textContent === 'Commit').click();
    await until(() => /Committed abc1234/.test($('.cstatus')?.textContent || ''), 'committed');
    assert.equal($('.cstatus').textContent, 'Committed abc1234 “Fix the total”.');
    assert.equal(doc.activeElement, $('.cstatus'), 'focus on the outcome, not lost with the redrawn list');
    assert.equal($$('.cfiles li').length, 1);
    assert.equal($('#cmsg').value, '');

    calls.reply.push = () => { sum = summary({ mayCommit: true, ahead: 0, files: [FILES[2]] }); return json({ ok: true, branch: 'main', upstream: 'origin/main', output: '' }); };
    $$('.cform .btn').find(b => b.textContent === 'Push to origin/main').click();
    assert.equal($('.cconfirm p').textContent, 'Push 2 commits on main to origin/main?');
    $$('.cconfirm button').find(b => b.textContent === 'Push').click();
    await until(() => /Pushed to origin\/main/.test($('.cstatus')?.textContent || ''), 'pushed');
    assert.deepEqual(calls.find(c => c.p.endsWith('/push')).body, { confirm: true });
    assert.equal(doc.activeElement, $('.cstatus'), 'focus on the push outcome');
    assert.equal($$('.cform .btn').find(b => /^Push/.test(b.textContent)), undefined, 'nothing left to push');

    // A long list: the confirm step names the first files and says how many more; an incomplete list says so.
    const many = Array.from({ length: 20 }, (_, i) => ({ path: `src/f${String(i).padStart(2, '0')}.rs`, status: 'modified', staged: false, unstaged: true, added: 1, removed: 0, binary: false }));
    sum = summary({ mayCommit: true, files: many, incomplete: true, skipped: 2 });
    $('.cbar .textbtn').click();
    await until(() => $$('.cpick').length === 20, 'many files');
    assert.deepEqual(texts('.cwarn').map(t => t.split(':')[0]), ['This list may be incomplete', '2 changed files have names the phone can’t show safely (unusual characters)']);
    $('#cmsg').value = 'Many'; $('#cmsg').dispatchEvent(new w.Event('input'));
    commitBtn().click();
    assert.deepEqual(texts('.cconfirm-files li'), [...many.slice(0, 7).map(f => f.path), 'and 13 more']);
    w.__stub = null;
    dom.window.close();
    use(main);
  });

  await step('no script errors in the app', async () => {
    assert.deepEqual(scriptErrors, []);
  });
} finally {
  for (const win of windows) win.close();
  server.kill('SIGTERM');
  agent.kill('SIGKILL');
  pushServer.close();
  await sleep(300);
  fs.rmSync(root, { recursive: true, force: true });
}
console.log(failures ? `\n${failures} FAILED, ${passes} passed` : `\nall ${passes} passed`);
process.exit(failures ? 1 : 0);
