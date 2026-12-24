// Keeps the whole export in the browser. A new export has a new version. The browser downloads it in the
// background and switches to it once every tab of the old one is closed.
const prefix = `amper ${self.registration.scope} `;
const cache = prefix + VERSION;

self.addEventListener("install", event => event.waitUntil(caches.open(cache).then(store =>
    store.addAll(FILES.map(file => new Request(file, {cache: "no-cache", integrity: INTEGRITY[file]}))))));

self.addEventListener("activate", event => event.waitUntil(caches.keys().then(keys =>
    Promise.all(keys.filter(key => key.startsWith(prefix) && key !== cache).map(key => caches.delete(key))))));

self.addEventListener("fetch", event => {
    if (event.request.method === "GET" && event.request.url.startsWith(self.registration.scope)) {
        event.respondWith(answer(event.request));
    }
});

async function answer(request) {
    const store = await caches.open(cache);
    // The launcher keeps its settings in the query.
    const found = await store.match(request.url, {ignoreSearch: true});
    if (!found) return fetch(request);
    const range = /^bytes=(\d+)-(\d*)$/.exec(request.headers.get("range") ?? "");
    if (!range) return found;
    const body = await found.blob();
    const start = Number(range[1]);
    const end = range[2] ? Math.min(Number(range[2]) + 1, body.size) : body.size;
    if (start >= end) {
        return new Response(null, {status: 416, headers: {"Content-Range": `bytes */${body.size}`}});
    }
    return new Response(body.slice(start, end), {
        status: 206,
        headers: {
            "Content-Type": found.headers.get("Content-Type") ?? "application/octet-stream",
            "Content-Length": String(end - start),
            "Content-Range": `bytes ${start}-${end - 1}/${body.size}`,
        },
    });
}
