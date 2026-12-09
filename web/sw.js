// Kiteline service worker: keeps the app shell available offline (never caches /api/) and shows push
// notifications. Every push shows a notification: iOS drops the subscription otherwise.
const SHELL = 'kl-shell-v3';
const FILES = [
  '/', '/app.js', '/styles.css', '/changes.js', '/changes.css', '/manifest.webmanifest', '/icon.svg', '/icon-180.png', '/icon-192.png',
  '/fonts/schibsted-grotesk-latin-wght-normal.woff2', '/fonts/schibsted-grotesk-latin-ext-wght-normal.woff2',
  '/fonts/commit-mono-latin-400-normal.woff2',
];
// A tapped notification's session, for a page that was frozen when the tap's message came (iOS loses those).
const TARGET_CACHE = 'kl-open';
const TARGET_KEY = '/__kl/open';

self.addEventListener('install', e => {
  e.waitUntil(caches.open(SHELL).then(c => c.addAll(FILES)).then(() => self.skipWaiting()));
});

self.addEventListener('activate', e => {
  e.waitUntil(
    caches.keys().then(keys => Promise.all(keys.filter(k => k !== SHELL && k !== TARGET_CACHE).map(k => caches.delete(k)))).then(() => self.clients.claim())
  );
});

self.addEventListener('fetch', e => {
  const url = new URL(e.request.url);
  if (e.request.method !== 'GET' || url.origin !== location.origin || url.pathname.startsWith('/api/')) return;
  // Network first so updates land at once; fall back to the cached shell when offline.
  e.respondWith(
    fetch(e.request)
      .then(res => {
        if (res.ok && FILES.includes(url.pathname)) {
          // One entry per file: the app shell is cached as '/' whatever the query (/?s=<id> must not add entries).
          const copy = res.clone();
          caches.open(SHELL).then(c => c.put(e.request.mode === 'navigate' || url.pathname === '/' ? '/' : url.pathname, copy));
        }
        return res;
      })
      .catch(() => caches.match(e.request, { ignoreSearch: true }).then(hit => hit || caches.match('/')))
  );
});

// ---------- Push ----------
const HEADINGS = { approval: a => `${a} needs you`, asking: a => `${a} is waiting for you`, finished: a => `${a} finished` };
// Cut on code points, so an emoji or other astral character is never split in half.
const text = (v, max) => (typeof v === 'string' ? Array.from(v).slice(0, max).join('') : '');
const GENERIC = { title: 'Kiteline', options: { icon: '/icon-192.png', badge: '/icon-192.png', body: '', tag: 'kl', data: { url: '/' } } };

// What to show for a push payload ({ v, kind, sessionId, agent, title, ts, detail? }). Anything else gets a plain
// "Kiteline" notification that opens the app.
function notice(data) {
  const base = { icon: '/icon-192.png', badge: '/icon-192.png', renotify: true };
  if (!data || data.v !== 1 || typeof data.kind !== 'string') {
    return { title: 'Kiteline', options: { ...base, body: '', tag: 'kl', data: { url: '/' } } };
  }
  const ts = typeof data.ts === 'number' ? data.ts : Date.now();
  if (data.kind === 'test') {
    return { title: 'Kiteline notifications work', options: { ...base, body: text(data.title, 120), tag: 'test', timestamp: ts, data: { url: '/' } } };
  }
  // Longer ids are not real session ids (the server sends none over 256): open the list instead.
  const id = typeof data.sessionId === 'string' && data.sessionId.length <= 256 ? data.sessionId : '';
  const heading = (Object.hasOwn(HEADINGS, data.kind) ? HEADINGS[data.kind] : HEADINGS.approval)(text(data.agent, 40) || 'Your agent');
  const title = text(data.title, 120) || 'a session';
  const detail = text(data.detail, 200);
  return {
    title: heading,
    options: {
      ...base,
      body: detail ? `${detail}\n${title}` : title,
      // One notification per session: a newer one replaces it (and still alerts, thanks to renotify).
      tag: id ? `s:${id}` : 'kl',
      timestamp: ts,
      data: { url: id ? `/?s=${encodeURIComponent(id)}` : '/', sessionId: id || null },
    },
  };
}

self.addEventListener('push', e => {
  let n = GENERIC;
  try { n = notice(e.data ? e.data.json() : null); } catch { n = GENERIC; }
  e.waitUntil(self.registration.showNotification(n.title, n.options));
});

// Bring the app to the notification's session: an open window is focused and told to route (no reload);
// otherwise a new window opens on /?s=<id>.
async function openTarget(data) {
  // Built here from the session id, never taken from the data: a window opens only on this app.
  const sessionId = data && typeof data.sessionId === 'string' && data.sessionId ? data.sessionId : null;
  const url = sessionId ? `/?s=${encodeURIComponent(sessionId)}` : '/';
  const wins = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
  const win = wins.find(w => new URL(w.url).origin === self.location.origin);
  if (!win) {
    await self.clients.openWindow(url);
    return 'opened';
  }
  if (sessionId) {
    try {
      const c = await caches.open(TARGET_CACHE);
      await c.put(TARGET_KEY, new Response(JSON.stringify({ sessionId, at: Date.now() }), { headers: { 'content-type': 'application/json' } }));
    } catch { /* storage off: the message below still works on a live page */ }
  }
  try { await win.focus(); } catch { /* not allowed: the page still gets the message */ }
  if (sessionId) win.postMessage({ type: 'open', sessionId });
  return 'focused';
}

self.addEventListener('notificationclick', e => {
  e.notification.close();
  e.waitUntil(openTarget(e.notification.data));
});

function keyBytes(b64) {
  const s = atob(b64.replace(/-/g, '+').replace(/_/g, '/') + '==='.slice((b64.length + 3) % 4));
  return Uint8Array.from(s, c => c.charCodeAt(0));
}

// Best effort: the browser replaced the subscription; tell the server about the new one. Only while this
// phone has notifications on: after "Turn off" the browser must not turn them back on by itself.
self.addEventListener('pushsubscriptionchange', e => {
  e.waitUntil((async () => {
    const r = await fetch('/api/push', { credentials: 'same-origin' });
    if (!r.ok) return;
    const state = await r.json();
    if (state.subscribed !== true) return;
    const sub = e.newSubscription ||
      await self.registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: keyBytes(state.publicKey) });
    await fetch('/api/push/subscription', {
      method: 'PUT', credentials: 'same-origin', headers: { 'content-type': 'application/json' }, body: JSON.stringify(sub.toJSON()),
    });
  })().catch(() => {}));
});
