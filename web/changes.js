// Kiteline phone app: the Changes view of a session (files the agent changed, their diffs, a comment on a line
// sent to the agent, and commit / push for a phone allowed to). Loaded before app.js; uses its helpers (h, api,
// show, setView, metaline, newId, clock…) only when called, so load order does not matter.
'use strict';

const changesUrl = (id, file) => `/?s=${encodeURIComponent(id)}&changes${file ? `&file=${encodeURIComponent(file)}` : ''}`;
const CH_STATUS = { modified: 'M', added: 'A', deleted: 'D', untracked: 'U', conflict: '!', typechange: 'T' };
const CH_WORD = { modified: 'modified', added: 'added', deleted: 'deleted', untracked: 'new file', conflict: 'conflict', typechange: 'type changed' };

// Conversation | Changes, under the meta line. Switching replaces the history entry: the two are siblings.
function sessionTabs(id, current) {
  const tab = (key, label, go) => h('button', {
    class: 'stab', type: 'button', 'aria-current': current === key ? 'page' : null,
    onclick: () => { if (current !== key) go(); },
  }, label);
  return h('nav', { class: 'stabs', 'aria-label': 'Session views' },
    tab('conversation', 'Conversation', () => { history.replaceState({ s: id }, '', `/?s=${encodeURIComponent(id)}`); openSession(id, false); }),
    tab('changes', 'Changes', () => { history.replaceState({ s: id, changes: 1 }, '', changesUrl(id)); openChanges(id, false); }));
}

// ---------- Screens: Changes (files list, or one file's diff) ----------
async function openChanges(id, push = true, file = null) {
  if (push) history.pushState({ s: id, changes: 1, file }, '', changesUrl(id, file));
  setView('changes');
  if (file) $('#backlabel').textContent = 'Changes';
  app.detailId = id;
  const s = app.sessions.find(x => x.id === id);
  const c = app.ch = { id, file, body: h('div', { class: 'cbody' }) };
  const meta = h('div', { class: 'metaline' });
  if (s) metaline(meta, s, false);
  show(h('h1', { class: 'otitle', text: s ? s.title : 'Session' }), meta, sessionTabs(id, 'changes'), c.body);
  if (file) await loadDiff(c); else await loadChanges(c);
}

const here = c => app.view === 'changes' && app.ch === c;

function countsEl(f) {
  if (f.binary) return h('span', { class: 'cnum' }, h('span', { class: 'm', text: 'binary' }));
  if (f.added == null) return h('span', { class: 'cnum' });
  return h('span', { class: 'cnum', 'aria-label': `${f.added} added, ${f.removed} removed` },
    h('span', { class: 'plus', text: `+${f.added}` }), h('span', { class: 'minus', text: `−${f.removed}` }));
}

async function loadChanges(c, keep) {
  const r = await api(`/api/sessions/${encodeURIComponent(c.id)}/changes`);
  if (!here(c)) return;
  if (r.status === 401 || r.status === 403) return boot();
  if (!r.ok) { c.body.replaceChildren(h('p', { class: 'err cerr', role: 'alert', text: r.body.error || `Couldn't read the changes (${r.status}).` })); return; }
  const b = c.sum = r.body;
  if (!b.repo) { c.body.replaceChildren(h('p', { class: 'cnote', text: b.message || 'Not a git repository.' })); return; }
  const where = b.detached ? 'detached HEAD' : b.branch || 'no branch';
  const track = b.upstream ? [`→ ${b.upstream}`, b.ahead ? `${b.ahead} ahead` : '', b.behind ? `${b.behind} behind` : ''].filter(Boolean).join(' · ') : 'no upstream';
  const refresh = h('button', { class: 'textbtn', type: 'button', onclick: () => loadChanges(c) }, 'Refresh');
  const kids = [h('div', { class: 'figbar cbar' }, h('span', { class: 'cwhere', text: `${b.folder} · ${where} ${track}` }), refresh)];
  const files = b.files || [];
  // A changed tracked file starts chosen when it first shows up; a new file (maybe build output or a secret) only
  // when ticked. A choice made on the phone is kept across refreshes.
  if (!c.pick) { c.pick = new Set(); c.seen = new Set(); }
  for (const f of files) if (!c.seen.has(f.path)) { c.seen.add(f.path); if (preselect(f)) c.pick.add(f.path); }
  for (const p of [...c.pick]) if (!files.some(f => f.path === p)) c.pick.delete(p);
  kids.push(h('div', { class: 'head' }, 'Changed files', h('span', { class: 'n', text: String(files.length + (b.moreFiles || 0)) })));
  if (!files.length) kids.push(h('p', { class: 'cnote', text: 'No changes: the files match the last commit.' }));
  else {
    kids.push(h('ul', { class: 'cfiles' }, files.map(f => {
      const pick = b.mayCommit ? h('label', { class: 'cpickw' }, h('input', { type: 'checkbox', class: 'cpick', 'aria-label': `Include ${f.path} in the commit`, checked: c.pick.has(f.path) || null,
        onchange: e => { if (e.target.checked) c.pick.add(f.path); else c.pick.delete(f.path); updateCommit(c); } })) : null;
      return h('li', {}, pick, h('button', { class: 'cfile', type: 'button', onclick: () => openChanges(c.id, true, f.path) },
        h('span', { class: `cst ${f.status}`, title: CH_WORD[f.status] || f.status, 'aria-label': CH_WORD[f.status] || f.status, text: CH_STATUS[f.status] || '?' }),
        h('span', { class: 'cpath', text: f.path }), countsEl(f)));
    })));
    if (b.moreFiles) kids.push(h('p', { class: 'cnote', text: `And ${b.moreFiles} more files: see them on the computer.` }));
  }
  if (b.incomplete) kids.push(h('p', { class: 'cnote cwarn', text: 'This list may be incomplete: git’s answer was too long, or the line counts could not be read. See the rest on the computer.' }));
  if (b.skipped) kids.push(h('p', { class: 'cnote cwarn', text: `${b.skipped === 1 ? '1 changed file has a name' : `${b.skipped} changed files have names`} the phone can’t show safely (unusual characters): see ${b.skipped === 1 ? 'it' : 'them'} on the computer.` }));
  kids.push(...actions(c, b, files, keep));
  c.body.replaceChildren(...kids);
  updateCommit(c);
}

const preselect = f => f.status !== 'untracked' && f.status !== 'conflict' && !(f.staged && f.unstaged);

// Commit and push, each behind a confirm step. Off for a phone not allowed on the computer.
function actions(c, b, files, keep) {
  const out = [];
  if (!b.mayCommit) {
    if (files.length || b.ahead) out.push(h('p', { class: 'cnote', text: 'To commit and push from this phone, allow it on your computer:' }), desk(b.allowCommand || 'kl devices allow-commit <id>'));
    return out;
  }
  // Focused after a commit or push, so a screen reader reads the outcome and the view shows it.
  const status = c.status = keep && c.status ? c.status : h('div', { class: 'cstatus', role: 'status', tabindex: '-1' });
  if (files.length) {
    const ta = c.msg = h('textarea', { id: 'cmsg', class: 'field', rows: 2, placeholder: 'What changed and why' });
    ta.value = (keep && c.draft) || '';
    ta.addEventListener('input', () => { c.draft = ta.value; });
    // What the confirm step shows is exactly what is sent: the files and message as they were when it opened.
    const go = c.commitBtn = h('button', { class: 'btn', type: 'button', onclick: () => {
      const paths = [...c.pick], message = ta.value;
      confirmStep(c, row, commitLabel(c), 'Commit', () => doCommit(c, paths, message), paths);
    } });
    const row = h('div', { class: 'cacts' }, go);
    out.push(h('div', { class: 'head' }, 'Commit'), h('div', { class: 'cform' }, h('label', { class: 'vh', for: 'cmsg', text: 'Commit message' }), ta, row));
  }
  if (b.upstream && b.ahead && !b.detached) {
    const n = b.ahead === 1 ? '1 commit' : `${b.ahead} commits`;
    const go = h('button', { class: 'btn line', type: 'button', onclick: () => confirmStep(c, row, `Push ${n} on ${b.branch} to ${b.upstream}?`, 'Push', () => doPush(c)) }, `Push to ${b.upstream}`);
    const row = h('div', { class: 'cacts' }, go);
    out.push(h('div', { class: 'head' }, 'Push'), h('div', { class: 'cform' }, row));
  }
  out.push(status);
  return out;
}

const commitLabel = c => { const n = c.pick.size; return `Commit ${n === 1 ? '1 file' : `${n} files`} to ${c.sum.detached ? 'detached HEAD' : c.sum.branch}? Hooks run on the computer.`; };

function updateCommit(c) {
  if (!c.commitBtn) return;
  const n = c.pick.size;
  c.commitBtn.textContent = n === 1 ? 'Commit 1 file' : `Commit ${n} files`;
  c.commitBtn.disabled = !n;
}

// The files a commit will take, by name: all of a short list; a long one ends "and N more".
const CONFIRM_FILES = 8;
function fileList(paths) {
  const shown = paths.length > CONFIRM_FILES ? paths.slice(0, CONFIRM_FILES - 1) : paths;
  const items = shown.map(p => h('li', { text: p }));
  if (shown.length < paths.length) items.push(h('li', { class: 'more', text: `and ${paths.length - shown.length} more` }));
  return h('ul', { class: 'cconfirm-files', 'aria-label': 'Files to commit' }, items);
}

// Replace a button row with "question · (files) · Cancel · Do it" until answered.
function confirmStep(c, row, question, verb, run, files) {
  if (c.msg && verb === 'Commit' && !c.msg.value.trim()) { setStatus(c, 'Write a commit message first.', true); c.msg.focus(); return; }
  const before = [...row.childNodes];
  const yes = h('button', { class: 'btn', type: 'button' }, verb);
  const no = h('button', { class: 'btn line', type: 'button' }, 'Cancel');
  const box = h('div', { class: 'cconfirm', role: 'group', 'aria-label': `Confirm ${verb.toLowerCase()}` }, h('p', { text: question }), files ? fileList(files) : null, h('div', { class: 'cacts' }, no, yes));
  no.addEventListener('click', () => { row.replaceChildren(...before); before[0].focus(); });
  yes.addEventListener('click', async () => { yes.disabled = true; no.disabled = true; setStatus(c, `${verb === 'Push' ? 'Pushing' : 'Committing'}…`); await run(); });
  row.replaceChildren(box);
  yes.focus();
}

function setStatus(c, text, bad, output) {
  if (!c.status) return;
  const out = output ? [h('pre', { class: 'cout', tabindex: '0', 'aria-label': 'Output', text: output })] : [];
  c.status.replaceChildren(h('p', { class: bad ? 'err' : 'cok', text }), ...out);
}

// After a commit or push the list is redrawn; focus goes to the outcome (not lost on a removed button).
function showOutcome(c, text, bad, output) {
  setStatus(c, text, bad, output);
  if (c.status && c.status.isConnected) c.status.focus({ preventScroll: false });
}

async function doCommit(c, paths, message) {
  const r = await api(`/api/sessions/${encodeURIComponent(c.id)}/commit`, { method: 'POST', body: JSON.stringify({ message, paths, confirm: true }) });
  if (!here(c)) return;
  if (r.ok) {
    c.draft = '';
    c.pick = null;
    await loadChanges(c, true);
    showOutcome(c, `Committed ${r.body.commit} “${r.body.subject}”.`);
  } else {
    await loadChanges(c, true);
    showOutcome(c, r.body.error || `Not committed (${r.status}).`, true, r.body.output);
  }
}

async function doPush(c) {
  const r = await api(`/api/sessions/${encodeURIComponent(c.id)}/push`, { method: 'POST', body: JSON.stringify({ confirm: true }) });
  if (!here(c)) return;
  await loadChanges(c, true);
  if (r.ok) showOutcome(c, `Pushed to ${r.body.upstream}.`);
  else showOutcome(c, r.body.error || `Not pushed (${r.status}).`, true, r.body.output);
}

// ---------- One file's diff; tap a line to comment on it ----------
function parseDiff(text) {
  const out = [];
  let o = 0, n = 0, hunk = false;
  for (const raw of text.split('\n')) {
    const m = raw.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
    if (m) { o = +m[1]; n = +m[2]; hunk = true; out.push({ kind: 'hunk', text: raw }); continue; }
    if (raw.startsWith('diff --git ')) { hunk = false; continue; }
    if (!hunk) continue; // file header lines
    if (raw.startsWith('+')) out.push({ kind: 'add', n: n++, text: raw.slice(1) });
    else if (raw.startsWith('-')) out.push({ kind: 'del', o: o++, text: raw.slice(1) });
    else if (raw.startsWith(' ')) out.push({ kind: 'ctx', o: o++, n: n++, text: raw.slice(1) });
    else if (raw.startsWith('\\')) out.push({ kind: 'meta', text: raw.slice(2) });
  }
  return out;
}

// A path as the agent reads it: plain when it is plain, else in double quotes with JSON escapes (spaces, quotes,
// backslashes and anything unusual stay one unambiguous token). Control characters never get this far.
const BAD_PATH = /[\u0000-\u001f\u007f-\u009f\u2028\u2029]/;
const quotePath = p => /^[\w./@+-]+$/.test(p) ? p : JSON.stringify(p);

// What the agent gets: "In path:line — note" (a removed line says so). null: a path that can't be named safely.
function commentText(path, l, note) {
  if (BAD_PATH.test(path)) return null;
  const at = `${quotePath(path)}:${l.kind === 'del' ? l.o : l.n}`;
  return l.kind === 'del' ? `In ${at} (removed line) — ${note}` : `In ${at} — ${note}`;
}

async function loadDiff(c) {
  const r = await api(`/api/sessions/${encodeURIComponent(c.id)}/changes/file?path=${encodeURIComponent(c.file)}`);
  if (!here(c)) return;
  if (r.status === 401 || r.status === 403) return boot();
  const top = h('div', { class: 'figbar cbar' }, h('span', { class: 'cwhere', text: c.file }), r.ok ? h('span', { text: CH_WORD[r.body.status] || r.body.status }) : null);
  if (!r.ok) { c.body.replaceChildren(top, h('p', { class: 'err cerr', role: 'alert', text: r.body.error || `Couldn't read the diff (${r.status}).` })); return; }
  const d = r.body;
  const kids = [top];
  if (d.note) kids.push(h('p', { class: 'cnote', text: d.note }));
  if (d.binary) { kids.push(h('p', { class: 'cnote', text: 'Binary file: no text to show.' })); c.body.replaceChildren(...kids); return; }
  const lines = parseDiff(d.diff || '');
  if (!lines.length) kids.push(h('p', { class: 'cnote', text: 'No text changes (only the file mode or a link changed).' }));
  kids.push(h('p', { class: 'chint', text: 'Tap a line to send the agent a comment on it.' }));
  const box = h('div', { class: 'diff', role: 'list', 'aria-label': `Changes in ${c.file}` });
  for (const l of lines) {
    if (l.kind === 'hunk' || l.kind === 'meta') { box.append(h('div', { class: `dl ${l.kind}`, role: 'listitem', text: l.text })); continue; }
    const num = l.kind === 'del' ? l.o : l.n;
    const sign = l.kind === 'add' ? '+' : l.kind === 'del' ? '−' : ' ';
    const what = l.kind === 'add' ? 'added' : l.kind === 'del' ? 'removed' : '';
    const btn = h('button', { class: `dl ${l.kind}`, type: 'button', 'aria-label': `Line ${num}${what ? `, ${what}` : ''}: ${l.text || 'blank'}. Comment` },
      h('span', { class: 'ln', 'aria-hidden': 'true', text: String(num) }), h('span', { class: 'sg', 'aria-hidden': 'true', text: sign }),
      h('span', { class: 'tx', 'aria-hidden': 'true', text: l.text }));
    btn.addEventListener('click', () => commentForm(c, btn, l));
    box.append(h('div', { role: 'listitem' }, btn));
  }
  kids.push(box);
  c.body.replaceChildren(...kids);
}

function commentForm(c, btn, l) {
  const item = btn.parentNode;
  if (item.nextSibling && item.nextSibling.classList && item.nextSibling.classList.contains('ccomment')) { item.nextSibling.querySelector('textarea').focus(); return; }
  const num = l.kind === 'del' ? l.o : l.n;
  const id = `cc-${l.kind}-${num}`;
  const ta = h('textarea', { id, class: 'field', rows: 2, placeholder: 'Your note for the agent' });
  const status = h('p', { class: 'cstatus', role: 'status' });
  const send = h('button', { class: 'btn', type: 'submit' }, 'Send to agent');
  const cancel = h('button', { class: 'btn line', type: 'button', onclick: () => { form.remove(); btn.focus(); } }, 'Cancel');
  let pend = null;
  const form = h('form', {
    class: 'ccomment', role: 'listitem',
    onsubmit: async e => {
      e.preventDefault();
      const note = ta.value.trim();
      if (!note) { status.className = 'cstatus err'; status.textContent = 'Write a note first.'; return; }
      const text = commentText(c.file, l, note);
      if (!text) { status.className = 'cstatus err'; status.textContent = 'This file’s name has control characters: comment on it at the computer.'; return; }
      // The same text after a failure keeps its delivery id: the server never types it twice.
      if (!pend || pend.text !== text) pend = { id: newId(), text };
      send.disabled = true; status.className = 'cstatus'; status.textContent = 'Sending…';
      const r = await api(`/api/sessions/${encodeURIComponent(c.id)}/send`, { method: 'POST', body: JSON.stringify({ text, deliveryId: pend.id }) },
        'No connection. Tap Send again: it will not be sent twice.');
      send.disabled = false;
      if (r.ok) {
        status.textContent = r.body.status === 'delivered' ? `Delivered ✓ ${clock(new Date())}` : 'Sent (not confirmed yet)';
        ta.value = ''; pend = null;
      } else { status.className = 'cstatus err'; status.textContent = r.body.error || `Not sent (${r.status})`; }
    },
  }, h('label', { for: id, text: `Comment on ${c.file}:${num}${l.kind === 'del' ? ' (removed line)' : ''}` }), ta, h('div', { class: 'cacts' }, cancel, send), status);
  item.after(form);
  ta.focus();
}

// ---------- Settings: this phone's "May commit and push" ----------
// Only the computer turns it on (`kl devices allow-commit <id>`); the phone can turn it off for itself.
function commitSetting(devices) {
  const me = (devices || []).find(d => d.current);
  if (!me) return null;
  const head = h('div', { class: 'head' }, 'Changes');
  const list = h('ul', { class: 'set' });
  const how = h('div', { class: 'mc-how' });
  const err = h('p', { class: 'err', role: 'alert' });
  const draw = on => {
    const state = h('span', { class: 'st', tabindex: '-1', text: on ? 'On' : 'Off' });
    const off = on ? h('button', { class: 'btn line', type: 'button', 'aria-describedby': 'mc-t' }, 'Turn off') : null;
    list.replaceChildren(h('li', { class: 'push mc' },
      h('span', { class: 'main' }, h('span', { class: 't', id: 'mc-t' }, 'May commit and push', state),
        h('span', { class: 'd', id: 'mc-d', text: on
          ? 'This phone may commit an agent’s changes and push them to the upstream branch. Each asks you to confirm; git hooks still run.'
          : 'This phone can look at changes, not commit or push them. Allowing it is done on your computer.' })),
      off, err));
    how.replaceChildren(...(on ? [] : [h('p', { class: 'cap-note', text: 'To allow this phone, on your computer:' }), desk(`kl devices allow-commit ${me.id}`)]));
    if (off) off.addEventListener('click', async () => {
      off.disabled = true; err.textContent = '';
      const r = await api('/api/device/permissions', { method: 'PUT', body: JSON.stringify({ mayCommit: false }) });
      if (r.ok) { draw(false); list.querySelector('.st').focus(); } else { off.disabled = false; err.textContent = r.body.error || `Not changed (${r.status}).`; }
    });
  };
  draw(!!me.mayCommit);
  return [head, list, how];
}
