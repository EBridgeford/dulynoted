/*
 * The offline shell. The server replaces __BUILD__ with a hash of the embedded assets, so a deploy
 * activates a new worker and the old cache goes away; nothing here migrates an older shell.
 */
const CACHE = "dulynoted-__BUILD__";
const SHELL = ["/", "/app.js", "/core.js", "/style.css", "/manifest.webmanifest", "/icon.svg", "/icon-180.png"];
const SHELL_PATHS = new Set(SHELL);

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(CACHE)
      .then((cache) => cache.addAll(SHELL))
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) => Promise.all(keys.filter((key) => key !== CACHE).map((key) => caches.delete(key))))
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (request.method !== "GET") return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  if (url.pathname.startsWith("/api/") || url.pathname === "/healthz") return;
  if (request.mode === "navigate") {
    event.respondWith(networkFirst(request, "/", true));
    return;
  }
  if (SHELL_PATHS.has(url.pathname)) event.respondWith(networkFirst(request, url.pathname, false));
});

/** Network first so a deploy shows up at once; the cached copy is what opens offline. */
function networkFirst(request, key, navigation) {
  const network = fetch(request, navigation ? { cache: "no-cache" } : undefined);
  return Promise.race([network, timeout(3000)])
    .then((response) => {
      if (response && response.ok) {
        const copy = response.clone();
        caches.open(CACHE).then((cache) => cache.put(key, copy)).catch(() => {});
        return response;
      }
      return fromCache(key);
    })
    .catch(() => fromCache(key));
}

function fromCache(key) {
  return caches.match(key).then((cached) => cached ?? Response.error());
}

function timeout(ms) {
  return new Promise((resolve) => {
    setTimeout(() => resolve(null), ms);
  });
}
