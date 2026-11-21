// End-to-end UI test: real `kl` server + fixture transcripts + the web app running in jsdom.
// Run: (cd web/test && npm install && node ui.test.js)   needs target/debug/kl built.
import { JSDOM, ResourceLoader, VirtualConsole, CookieJar } from 'jsdom';
import { spawn, execFileSync } from 'node:child_process';
import net from 'node:net';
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
  try { await fn(); passes++; console.log(`PASS  ${name}`); } catch (e) { failures++; console.log(`FAIL  ${name}\n      ${e.stack.split('\n').slice(0, 3).join('\n      ')}`); }
}

const scriptErrors = [];
const windows = []; // closed before the server stops, so no page polls a dead server
const json = (body, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
let jar = new CookieJar();

/** Open the app in jsdom: fetch bound to the cookie jar with an optional stub (`w.__stub`), a manual
 *  EventSource (`w.__es.emit`), a settable guard clock (`w.__clock` drives performance.now) and, with
 *  `reduce`, a phone that asks for reduced motion. */
async function open(url, { reduce = false, stub = null } = {}) {
  const virtualConsole = new VirtualConsole();
  virtualConsole.on('jsdomError', e => scriptErrors.push(e.message));
  virtualConsole.on('error', e => scriptErrors.push(String(e)));
  const myJar = jar;
  const dom = await JSDOM.fromURL(url, {
    runScripts: 'dangerously', resources: new ResourceLoader(), pretendToBeVisual: true, virtualConsole, cookieJar: myJar,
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
const server = spawn(KL, ['serve', '--port', String(PORT)], { env, stdio: ['ignore', 'inherit', 'inherit'] });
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
  async function ask(command) {
    const n = (await serverApprovals()).approvals.length;
    const sock = net.createConnection(path.join(root, 'data', 'kl.sock'));
    const hook = { reply: '', sock };
    sock.on('data', d => { hook.reply += d; });
    await new Promise(r => sock.on('connect', r));
    sock.write(JSON.stringify({ hook_event_name: 'PermissionRequest', session_id: 'abc', cwd: '/work/app', permission_mode: 'default',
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

  await step('settings: devices, Coming soon (no toggle), offline errors in place; sign out → sign in → Open sessions lands on the list', async () => {
    $('#menu').click();
    await until(() => /this phone/.test($('.set')?.textContent || ''), 'devices');
    assert.deepEqual(texts('h1'), ['Settings']);
    assert.match($('.set li').textContent, /Approved, seen now · /);
    assert.equal($('.pill.soon').textContent, 'Coming soon');
    assert.equal($$('input[type=checkbox], [role=switch]').length, 0, 'no push toggle');
    assert.equal($('.desk').textContent, '$ kl devices revoke <id>');
    assert.deepEqual(texts('.head').map(t => t.replace(/\d+$/, '')), ['Devices', 'Notifications', 'Home screen', 'About']);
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
    await until(() => view() === 'settings', 'popstate forward to settings');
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

  await step('no script errors in the app', async () => {
    assert.deepEqual(scriptErrors, []);
  });
} finally {
  for (const win of windows) win.close();
  server.kill('SIGTERM');
  agent.kill('SIGKILL');
  await sleep(300);
  fs.rmSync(root, { recursive: true, force: true });
}
console.log(failures ? `\n${failures} FAILED, ${passes} passed` : `\nall ${passes} passed`);
process.exit(failures ? 1 : 0);
