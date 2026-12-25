// Launcher and offline worker rules without a browser or an export. Run with: node --test ci/browser/launcher_tests.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

const read = path => readFileSync(new URL(`../../${path}`, import.meta.url), "utf8");

test("a listener hears about the WebGL2 restart before the page goes away", async () => {
  const order = [];
  const window = new EventTarget();
  const wasm = `data:text/javascript,export default async () => {
    globalThis.window.amper.graphics("requesting-device");
    globalThis.window.amper.graphics("device-lost");
    globalThis.window.amper.graphics("device-lost");
  }`;
  const canvas = new EventTarget();
  Object.assign(globalThis, {
    window,
    document: { querySelector: () => canvas, getElementById: () => null },
    location: {
      href: "http://localhost/game?keep=1#hash",
      replace: url => order.push(["replace", String(url)]),
    },
  });
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: { gpu: { requestAdapter: async () => ({}) } },
  });
  window.addEventListener("amper-restart", event => order.push(["event", event.detail]));
  const source = read("scripts/web-launcher.js")
    .replace("import(`./${backend}/${file}`)", `import(${JSON.stringify(wasm)})`);
  assert(source.includes(JSON.stringify(wasm)));
  const { default: init } = await import(`data:text/javascript,${encodeURIComponent(source)}`);
  await init();
  assert.deepEqual(order, [
    ["event", { reason: "device-lost", backend: "webgl2" }],
    ["replace", "http://localhost/game?keep=1&amper-retry=device-lost#hash"],
  ]);
});

test("the offline worker answers from its own version and drops older ones", async () => {
  const scope = "https://games.test/cats/";
  const stores = new Map();
  const handlers = {};
  const checked = [];
  const store = () => {
    const files = new Map();
    return {
      files,
      addAll: async requests => {
        for (const { url } of requests) {
          files.set(new URL(url, scope).href, new Response("0123456789", { headers: { "Content-Type": "audio/ogg" } }));
        }
      },
      match: async (url, { ignoreSearch }) => {
        assert(ignoreSearch);
        const key = new URL(url);
        key.search = "";
        return files.get(key.href)?.clone();
      },
    };
  };
  const caches = {
    open: async name => stores.get(name) ?? stores.set(name, store()).get(name),
    keys: async () => [...stores.keys()],
    delete: async name => stores.delete(name),
  };
  vm.runInNewContext(
    `const VERSION = "new"; const FILES = ["./", "./a.ogg"];
     const INTEGRITY = {"./": "sha256-page", "./a.ogg": "sha256-sound"};${read("crates/amper_tools/src/export/desktop/offline.js")}`,
    {
      self: { registration: { scope }, addEventListener: (name, run) => { handlers[name] = run; } },
      caches, Response, Number, Math,
      Request: class { constructor(url, options) { this.url = url; checked.push([url, options.integrity]); } },
      fetch: async () => new Response("network"),
    },
  );
  const fire = async (name, request) => {
    let done;
    handlers[name]({ request, waitUntil: p => { done = p; }, respondWith: p => { done = p; } });
    return done;
  };
  await caches.open(`amper ${scope} old`);
  await caches.open("amper https://games.test/dogs/ old");
  await fire("install");
  assert.deepEqual(checked, [["./", "sha256-page"], ["./a.ogg", "sha256-sound"]]);
  await fire("activate");
  assert.deepEqual([...stores.keys()], ["amper https://games.test/dogs/ old", `amper ${scope} new`]);

  const get = (url, headers = {}, method = "GET") => fire("fetch", { url, method, headers: new Headers(headers) });
  assert.equal(await (await get(`${scope}?amper-backend=webgl2`)).text(), "0123456789");
  assert.equal(await (await get(`${scope}scores`)).text(), "network");
  assert.equal(await get(`${scope}a.ogg`, {}, "POST"), undefined);
  assert.equal(await get("https://games.test/dogs/"), undefined);
  const part = await get(`${scope}a.ogg`, { range: "bytes=2-4" });
  assert.equal(part.status, 206);
  assert.equal(part.headers.get("Content-Range"), "bytes 2-4/10");
  assert.equal(await part.text(), "234");
  assert.equal((await get(`${scope}a.ogg`, { range: "bytes=10-" })).status, 416);
});
