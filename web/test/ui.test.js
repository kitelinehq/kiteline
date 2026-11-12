// End-to-end UI test: real `kl` server + fixture transcripts + the web app running in jsdom.
// Run: (cd web/test && npm install && node ui.test.js)   needs target/debug/kl built.
import { JSDOM, ResourceLoader } from 'jsdom';
import { spawn, execFileSync } from 'node:child_process';
import net from 'node:net';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import assert from 'node:assert/strict';

const KL = path.resolve(import.meta.dirname, '../../target/debug/kl');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'kl-ui-'));
const env = { ...process.env, KITELINE_HOME: path.join(root, 'data'), KITELINE_AGENT_HOME: path.join(root, 'home'), KL_LOG: 'warn' };
const PORT = 20000 + Math.floor(Math.random() * 20000);
const BASE = `http://127.0.0.1:${PORT}`;
let failures = 0;

function fixture() {
  const proj = path.join(root, 'home/.claude/projects/-work-app');
  fs.mkdirSync(proj, { recursive: true });
  const rows = [
    { type: 'user', sessionId: 'abc', cwd: '/work/app', timestamp: '2026-11-05T10:00:00Z', message: { role: 'user', content: 'Fix the login bug <script>alert(1)</script>' } },
    { type: 'assistant', sessionId: 'abc', timestamp: '2026-11-05T10:00:05Z', message: { role: 'assistant', model: 'claude-opus-5-5', content: [{ type: 'text', text: 'Done. **Root cause**: `token` expiry.\n\n```js\nif (a < b) ok();\n```\n\n- one\n- two' }] } },
  ];
  fs.writeFileSync(path.join(proj, 'abc.jsonl'), rows.map(r => JSON.stringify(r)).join('\n') + '\n');
  const cdir = path.join(root, 'home/.codex/sessions/2026/11/05');
  fs.mkdirSync(cdir, { recursive: true });
  fs.writeFileSync(path.join(cdir, 'rollout-2026-11-05T09-00-00-019a0c3e-1111-7222-8333-444455556666.jsonl'),
    [{ type: 'session_meta', payload: { cwd: '/work/api' } },
     { type: 'response_item', payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'Speed up the API tests' }] } }]
      .map(r => JSON.stringify(r)).join('\n') + '\n');
}

const sleep = ms => new Promise(r => setTimeout(r, ms));
async function until(fn, what, ms = 8000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { const v = fn(); if (v) return v; await sleep(50); }
  throw new Error(`timed out waiting for ${what}`);
}

async function step(name, fn) {
  try { await fn(); console.log(`PASS  ${name}`); } catch (e) { failures++; console.log(`FAIL  ${name}\n      ${e.stack.split('\n').slice(0, 3).join('\n      ')}`); }
}

/** Open the app in jsdom with fetch bound to jsdom's cookie jar, and a manual EventSource. */
async function open(url) {
  const dom = await JSDOM.fromURL(url, {
    runScripts: 'dangerously', resources: new ResourceLoader(), pretendToBeVisual: true,
    beforeParse(w) {
      const jar = dom_jar.jar;
      w.fetch = async (p, opts = {}) => {
        const u = new URL(p, w.location.href).href;
        const headers = { ...(opts.headers || {}), cookie: jar.getCookieStringSync(u) };
        if (opts.method && opts.method !== 'GET') headers.origin = w.location.origin;
        const res = await fetch(u, { ...opts, headers });
        for (const c of res.headers.getSetCookie()) jar.setCookieSync(c, u);
        return res;
      };
      w.EventSource = class { constructor() { w.__es = this; this.readyState = 1; this.l = {}; } addEventListener(k, f) { (this.l[k] ||= []).push(f); } close() { this.readyState = 2; } emit(k, data) { (this.l[k] || []).forEach(f => f({ data })); } };
      w.EventSource.CLOSED = 2;
      w.matchMedia = () => ({ matches: false, addEventListener() {} });
      w.scrollTo = () => {};
    },
    cookieJar: dom_jar.jar,
  });
  return dom;
}
const dom_jar = {};

fixture();
execFileSync(KL, ['setup', '--password-stdin'], { env, input: 'correct horse\n' });
const server = spawn(KL, ['serve', '--port', String(PORT)], { env, stdio: ['ignore', 'inherit', 'inherit'] });
process.on('exit', () => server.kill('SIGKILL'));
process.on('uncaughtException', e => { console.log(`FAIL  uncaught: ${e.stack}`); process.exit(1); });
try {
  await until(async () => true, 'start', 100);
  for (let i = 0; i < 100; i++) { try { if ((await fetch(`${BASE}/api/health`)).ok) break; } catch {} await sleep(100); }
  const { CookieJar } = await import('jsdom');
  dom_jar.jar = new CookieJar();

  let dom, doc;
  await step('first visit shows sign-in', async () => {
    dom = await open(`${BASE}/`); doc = dom.window.document;
    await until(() => doc.querySelector('#pw'), 'password field');
    assert.match(doc.body.textContent, /the computer must approve this phone/);
  });

  let deviceId;
  await step('wrong password shows error, right one goes to pending with approve command', async () => {
    doc.querySelector('#pw').value = 'wrong horse';
    doc.querySelector('form').dispatchEvent(new dom.window.Event('submit', { cancelable: true }));
    await until(() => /wrong password/.test(doc.querySelector('.err')?.textContent || ''), 'error text');
    doc.querySelector('#pw').value = 'correct horse';
    doc.querySelector('form').dispatchEvent(new dom.window.Event('submit', { cancelable: true }));
    const code = await until(() => doc.querySelector('pre code')?.textContent, 'approve command');
    assert.match(code, /^kl devices approve \S+$/);
    deviceId = code.split(' ').pop();
  });

  await step('CLI approval moves the phone to the session list by itself', async () => {
    execFileSync(KL, ['devices', 'approve', deviceId], { env });
    await until(() => doc.querySelectorAll('.item').length === 2, 'two sessions', 10000);
    const text = doc.body.textContent;
    assert.match(text, /Fix the login bug/);
    assert.match(text, /Speed up the API tests/);
    assert.match(text, /History \(2\)/);
    assert.equal(doc.querySelectorAll('.chip').length, 3, 'All + Claude + Codex chips');
  });

  await step('filter chip and search narrow the list', async () => {
    [...doc.querySelectorAll('.chip')].find(c => c.textContent === 'Codex').click();
    await until(() => doc.querySelectorAll('.item').length === 1, 'codex only');
    [...doc.querySelectorAll('.chip')].find(c => c.textContent === 'All').click();
    const s = doc.querySelector('input[type=search]');
    s.value = 'login'; s.dispatchEvent(new dom.window.Event('input'));
    await until(() => doc.querySelectorAll('.item').length === 1, 'search');
    s.value = ''; s.dispatchEvent(new dom.window.Event('input'));
  });

  await step('session view renders Markdown safely', async () => {
    [...doc.querySelectorAll('.item')].find(i => /login/.test(i.textContent)).click();
    await until(() => doc.querySelectorAll('.msg').length === 2, 'messages');
    const msgs = doc.querySelector('.msgs');
    assert.equal(msgs.querySelectorAll('script').length, 0, 'no script element from message text');
    assert.match(msgs.textContent, /<script>alert\(1\)<\/script>/, 'shown as text');
    assert.equal(msgs.querySelector('strong').textContent, 'Root cause');
    assert.equal(msgs.querySelector('pre code').textContent, 'if (a < b) ok();');
    assert.equal(msgs.querySelectorAll('li').length, 2);
    assert.equal(dom.window.location.search, '?s=claude%3Aabc');
    assert.ok(!doc.querySelector('#back').hidden, 'back button');
  });

  await step('live update: transcript grows → phone shows the new message after an event', async () => {
    const f = path.join(root, 'home/.claude/projects/-work-app/abc.jsonl');
    fs.appendFileSync(f, JSON.stringify({ type: 'user', sessionId: 'abc', timestamp: '2026-11-05T10:01:00Z', message: { role: 'user', content: 'thanks' } }) + '\n');
    // Wait for the server's scanner to pick it up, then deliver the SSE event it would send.
    let v;
    for (let i = 0; i < 80; i++) {
      const r = await dom.window.fetch('/api/sessions'); const b = await r.json();
      if (b.sessions.find(s => s.id === 'claude:abc').lastPrompt === 'thanks') { v = b.v; break; }
      await sleep(100);
    }
    assert.ok(v, 'server rescanned');
    dom.window.__es.emit('sessions', v);
    await until(() => doc.querySelectorAll('.msg').length === 3, 'third message', 5000);
  });

  await step('history session: composer explains it is not running', async () => {
    await until(() => /Not running/.test(doc.querySelector('.composer')?.textContent || ''), 'composer note');
    assert.equal(doc.querySelector('#msg'), null, 'no message box for a session that is not running');
  });

  await step('approval: hook event → card on the phone → Allow reaches the waiting hook', async () => {
    const sock = net.createConnection(path.join(root, 'data', 'kl.sock'));
    let reply = '';
    sock.on('data', d => { reply += d; });
    await new Promise(r => sock.on('connect', r));
    sock.write(JSON.stringify({ hook_event_name: 'PermissionRequest', session_id: 'abc', cwd: '/work/app', permission_mode: 'default',
      tool_name: 'Bash', tool_input: { command: 'npm test -- --watch=false' }, transcript_path: '/secret/x.jsonl' }) + '\n');
    await sleep(300);
    dom.window.__es.emit('approvals', 'new');
    const card = await until(() => doc.querySelector('.approval'), 'approval card');
    assert.match(card.textContent, /npm test -- --watch=false/);
    assert.doesNotMatch(card.textContent, /secret/);
    assert.match(doc.querySelector('.meta').textContent, /Needs you/, 'session marked as needing you');
    [...card.querySelectorAll('button')].find(b => b.textContent === 'Allow').click();
    await until(() => reply.includes('allow'), 'hook got the answer');
    assert.deepEqual(JSON.parse(reply).hookSpecificOutput.decision, { behavior: 'allow' });
    sock.destroy();
    dom.window.__es.emit('approvals', 'done');
    await until(() => !doc.querySelector('.approval'), 'card gone');
  });

  await step('settings lists this phone; sign out returns to sign-in', async () => {
    doc.querySelector('#menu').click();
    await until(() => /this phone/.test(doc.body.textContent), 'devices');
    [...doc.querySelectorAll('button')].find(b => /Sign out/.test(b.textContent)).click();
    await until(() => doc.querySelector('#pw'), 'sign-in again');
    const list = execFileSync(KL, ['devices'], { env }).toString();
    assert.match(list, /No devices yet/);
  });

  await step('pairing link signs in without the password, once', async () => {
    const out = execFileSync(KL, ['pair', '--url', BASE], { env }).toString();
    const link = out.match(/http:\/\/127\.0\.0\.1:\d+\/#pair=[\w-]+/)[0];
    dom_jar.jar = new (await import('jsdom')).CookieJar();
    dom = await open(link); doc = dom.window.document;
    await until(() => doc.querySelectorAll('.item').length === 2, 'list without password or approval', 8000);
    assert.equal(dom.window.location.hash, '', 'code removed from the address bar');
    // Same link again in a fresh browser: code already used → password form with a reason.
    dom_jar.jar = new (await import('jsdom')).CookieJar();
    const again = await open(link); const d2 = again.window.document;
    await until(() => d2.querySelector('#pw'), 'password form');
    assert.match(d2.querySelector('.err').textContent, /already used|expired/);
    again.window.close();
  });

  await step('no SSE events (tunnel buffering) → polling still updates the list', async () => {
    // This page's EventSource stub never emits; after 6 s the app must poll.
    const f = path.join(root, 'home/.claude/projects/-work-app/abc.jsonl');
    fs.appendFileSync(f, JSON.stringify({ type: 'user', sessionId: 'abc', timestamp: '2026-11-05T10:02:00Z', message: { role: 'user', content: 'polled update arrives' } }) + '\n');
    await until(() => /polled update arrives/.test(doc.body.textContent), 'polled update', 20000);
  });
} finally {
  server.kill('SIGTERM');
  await sleep(300);
  fs.rmSync(root, { recursive: true, force: true });
}
console.log(failures ? `\n${failures} FAILED` : '\nall passed');
process.exit(failures ? 1 : 0);
