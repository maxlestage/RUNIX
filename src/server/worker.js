// The offline service worker of RUNIX (browsers only run service workers as scripts).
// Written by src/server/pwa.rs, which fills in the values between underscores.
//
// All the sites of https://maxlestage.github.io share one origin, so their caches too:
// the name of this one starts with its own prefix, and only such caches are deleted.
const PREFIX = __PREFIX__;
const CACHE = PREFIX + __VERSION__;
const BASE = new URL("./", self.location.href).pathname;
const LANGS = __LANGS__;
const PRECACHE = __PRECACHE__;

self.addEventListener("install", (event) => {
  event.waitUntil((async () => {
    const cache = await caches.open(CACHE);
    // "reload": the host lets browsers keep a file for ten minutes, and an old copy
    // must not enter the new cache.
    await cache.addAll(PRECACHE.map((url) => new Request(url, { cache: "reload" })));
    // The page open during the first visit was loaded before this worker: kept too.
    const pages = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
    await Promise.all(pages
      .map((page) => page.url.split("#")[0])
      .filter((url) => url.startsWith(self.location.origin + BASE))
      .map((url) => cache.add(url).catch(() => {})));
    await self.skipWaiting();
  })());
});

self.addEventListener("activate", (event) => {
  event.waitUntil((async () => {
    const names = await caches.keys();
    await Promise.all(names
      .filter((name) => name.startsWith(PREFIX) && name !== CACHE)
      .map((name) => caches.delete(name)));
    await self.clients.claim();
  })());
});

async function keep(request, response) {
  if (response.ok && response.type === "basic") {
    const cache = await caches.open(CACHE);
    await cache.put(request, response);
  }
}

// The offline page, in the language of the address, else of the browser.
function offline(path) {
  const lang = LANGS.find((code) => path.startsWith(`${BASE}${code}/`))
    || LANGS.find((code) => (navigator.language || "").startsWith(code))
    || LANGS[0];
  return `${BASE}${lang}/offline/`;
}

// Pages: the network first, always the latest version; without it, the copy.
async function page(event, url) {
  try {
    const response = await fetch(event.request);
    event.waitUntil(keep(event.request, response.clone()));
    return response;
  } catch {
    const cache = await caches.open(CACHE);
    return (await cache.match(event.request, { ignoreSearch: true }))
      || (await cache.match(offline(url.pathname)))
      || Response.error();
  }
}

// Files: the copy at once, refreshed behind.
async function file(event) {
  const cache = await caches.open(CACHE);
  const copy = await cache.match(event.request);
  const network = fetch(event.request).then((response) => {
    event.waitUntil(keep(event.request, response.clone()));
    return response;
  });
  if (!copy) return network;
  event.waitUntil(network.catch(() => {}));
  return copy;
}

self.addEventListener("fetch", (event) => {
  const { request } = event;
  const url = new URL(request.url);
  if (request.method !== "GET" || url.origin !== self.location.origin) return;
  if (!url.pathname.startsWith(BASE)) return;
  event.respondWith(request.mode === "navigate" ? page(event, url) : file(event));
});
