// Kiteline service worker: keeps the app shell available offline. Never caches /api/.
const SHELL = 'kl-shell-v2';
const FILES = [
  '/', '/app.js', '/styles.css', '/manifest.webmanifest', '/icon.svg', '/icon-180.png', '/icon-192.png',
  '/fonts/schibsted-grotesk-latin-wght-normal.woff2', '/fonts/schibsted-grotesk-latin-ext-wght-normal.woff2',
  '/fonts/commit-mono-latin-400-normal.woff2',
];

self.addEventListener('install', e => {
  e.waitUntil(caches.open(SHELL).then(c => c.addAll(FILES)).then(() => self.skipWaiting()));
});

self.addEventListener('activate', e => {
  e.waitUntil(
    caches.keys().then(keys => Promise.all(keys.filter(k => k !== SHELL).map(k => caches.delete(k)))).then(() => self.clients.claim())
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
