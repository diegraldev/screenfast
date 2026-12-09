// Migration worker for the retired browser build.
//
// Before the native rewrite, a Workbox worker at /sw.js controlled the whole origin and
// served the editor app shell from cache. That app is gone. This file replaces the old
// worker, clears every cache it created, unregisters itself and reloads open tabs so
// returning visitors get the current download page instead of a stale editor shell.
self.addEventListener('install', () => {
  self.skipWaiting();
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    (async () => {
      const keys = await caches.keys();
      await Promise.all(keys.map((key) => caches.delete(key)));
      await self.registration.unregister();
      await self.clients.claim();
      const clients = await self.clients.matchAll({ type: 'window' });
      for (const client of clients) {
        client.navigate(client.url).catch(() => {});
      }
    })(),
  );
});
