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
    document: Object.assign(new EventTarget(), {
      querySelector: () => canvas, querySelectorAll: () => [canvas], getElementById: () => null,
    }),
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

// Opens a page of a game at `href` and keeps what it does to its address. `lose` takes its device.
let opened = 0;
async function open(href, hidden = false, requestAdapter = async () => ({})) {
  const page = { href, log: [], alerts: [], window: new EventTarget() };
  const canvas = Object.assign(new EventTarget(), { getAttribute: () => null });
  page.document = Object.assign(new EventTarget(), {
    hidden,
    querySelectorAll: () => [canvas],
    getElementById: () => null,
    body: { prepend: el => page.alerts.push(el.textContent) },
    createElement: tag => tag === "canvas" ? { getContext: () => ({ getExtension: () => null }) }
      : { style: {}, setAttribute() {} },
  });
  Object.assign(globalThis, {
    window: page.window,
    document: page.document,
    history: { state: null, replaceState: (state, title, next) => { page.href = String(next); } },
    location: {
      get href() { return page.href; },
      replace: next => { page.href = String(next); page.log.push("replace"); },
      reload: () => page.log.push("reload"),
    },
  });
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: { gpu: { requestAdapter } },
  });
  page.window.addEventListener("amper-restart", ({ detail }) => page.log.push(`store for ${detail.backend}`));
  // The number makes every page load a new module.
  const source = `${read("scripts/web-launcher.js")}\n// ${opened += 1}`
    .replace("import(`./${backend}/${file}`)", `import("data:text/javascript,export default () => {}")`);
  const { default: init } = await import(`data:text/javascript,${encodeURIComponent(source)}`);
  await init();
  page.show = visible => {
    page.document.hidden = !visible;
    page.document.dispatchEvent(new Event("visibilitychange"));
  };
  page.draw = () => page.window.amper.graphics("High");
  page.lose = () => {
    if (page.window.amper.capabilities.backend === "webgl2") canvas.dispatchEvent(new Event("webglcontextlost"));
    else page.window.amper.graphics("device-lost");
  };
  return page;
}

test("a game that loses its device later reloads on the same backend, once its tab is visible", async () => {
  for (const [query, backend] of [["?keep=1", "webgpu"], ["?keep=1&amper-backend=webgl2", "webgl2"]]) {
    const seen = await open(`http://localhost/game${query}#hash`);
    seen.draw();
    seen.lose();
    seen.lose();
    assert.deepEqual(seen.log, [`store for ${backend}`, "reload"]);
    assert.match(seen.href.replace(`http://localhost/game${query}`, ""), /^&amper-resumed=\d+#hash$/);
    assert.deepEqual(seen.alerts, []);

    const slept = await open(`http://localhost/game${query}`, true);
    slept.draw();
    slept.lose();
    assert.deepEqual(slept.log, [`store for ${backend}`], "a hidden page waits");
    slept.show(true);
    slept.show(true);
    assert.deepEqual(slept.log, [`store for ${backend}`, "reload"]);
  }
});

test("a restart leaves the rest of the address as it was", async () => {
  const address = "http://localhost/game?sign=a%20b%2Fc+d&flag&empty=#a%20b";
  const [before, hash] = address.split("#");
  const page = await open(address);
  page.draw();
  page.lose();
  assert.match(page.href, /&amper-resumed=\d+#a%20b$/);
  assert.equal(page.href.replace(/&amper-resumed=\d+/, ""), address);

  const again = await open(page.href);
  assert.equal(again.href, address);
  again.draw();
  again.lose();
  assert.equal(again.href.replace(/&amper-resumed=\d+/, ""), `${before}&amper-retry=device-lost#${hash}`);
  assert.equal((await open(again.href)).href, address);
});

test("a page that may not change its address ends with a message", async () => {
  const page = await open("http://localhost/game");
  globalThis.history.replaceState = () => { throw new Error("SecurityError"); };
  page.draw();
  page.lose();
  assert.deepEqual(page.log, ["store for webgpu"]);
  assert.deepEqual(page.alerts, ["The browser stopped the game’s graphics. Reload to go on."]);
  assert.deepEqual(page.window.amper.capabilities.reasons, ["device-lost"]);
});

test("running out of graphics memory leaves the reload prompt in place", async () => {
  const page = await open("http://localhost/game");
  page.draw();
  page.window.amper.graphics("out-of-memory");
  // The device often goes with the memory. A reload would run into the same limit.
  page.lose();
  assert.deepEqual(page.log, []);
  assert.deepEqual(page.alerts, [], "the game shows its own");
  assert.deepEqual(page.window.amper.capabilities.reasons, ["out-of-memory"]);
  assert.equal(page.window.amper.capabilities.backend, "none");
});

test("a page that reloaded and loses its device at once ends with a message", async () => {
  const first = await open("http://localhost/game?amper-resumed=1");
  assert.equal(first.href, "http://localhost/game", "a reload by hand starts afresh");
  first.draw();
  first.lose();
  assert.deepEqual(first.log, ["store for webgl2", "replace"]);

  const second = await open(first.href);
  assert.equal(second.href, "http://localhost/game");
  second.draw();
  second.lose();
  assert.deepEqual(second.log, []);
  assert.deepEqual(second.alerts, ["The browser stopped the game’s graphics. Reload to go on."]);
});

test("a page that reloaded may do so again after it ran for a minute", async () => {
  const now = Date.now;
  let time = 1e6;
  Date.now = () => time;
  try {
    const page = await open("http://localhost/game?amper-retry=device-failed&amper-resumed=1");
    page.draw();
    time += 60000;
    page.lose();
    assert.deepEqual(page.log, ["store for webgl2", "reload"]);
    // The next page keeps to the backend that worked.
    assert.equal(page.href, "http://localhost/game?amper-resumed=1060000&amper-retry=device-failed");
  } finally {
    Date.now = now;
  }
});

test("a page that reloaded and sleeps again reloads again, but not without end", async () => {
  const now = Date.now;
  let time = 1e6;
  Date.now = () => time;
  try {
    for (const [query, backend] of [["", "webgpu"], ["?amper-backend=webgl2", "webgl2"]]) {
      let page = { href: `http://localhost/game${query}` };
      const start = async () => {
        page = await open(page.href);
        page.draw();
        time += 1000;
        page.show(false);
        time += 1000;
      };
      for (const [i, hidden] of [true, true, false].entries()) {
        await start();
        // The browser tells of the loss at once, or only when the player is back.
        if (hidden) page.lose();
        assert.deepEqual(page.log, hidden ? [`store for ${backend}`] : [], `loss ${i + 1}: a hidden page waits`);
        page.show(true);
        if (!hidden) page.lose();
        assert.deepEqual(page.log, [`store for ${backend}`, "reload"], `loss ${i + 1}`);
      }
      await start();
      page.lose();
      if (backend === "webgpu") {
        assert.deepEqual(page.log, ["store for webgl2"]);
        page.show(true);
        assert.deepEqual(page.log, ["store for webgl2", "replace"]);
        await start();
        page.lose();
      }
      assert.deepEqual(page.log, []);
      assert.deepEqual(page.alerts, ["The browser stopped the game’s graphics. Reload to go on."]);
      time += 1e6;

      // Awake for longer than a moment, a page that reloaded has lost a device that does not hold.
      page = await open(`http://localhost/game${query}${query ? "&" : "?"}amper-resumed=1`);
      page.draw();
      page.show(false);
      page.show(true);
      time += 5000;
      page.lose();
      assert.deepEqual(page.log, backend === "webgpu" ? ["store for webgl2", "replace"] : []);
    }
  } finally {
    Date.now = now;
  }
});

test("a page that loses its device again and again ends with a message", async () => {
  const now = Date.now;
  let time = 1e6;
  Date.now = () => time;
  try {
    const reload = ["store for webgpu", "reload"];
    let page = { href: "http://localhost/game" };
    const lose = async after => {
      page = await open(page.href);
      page.draw();
      time += after;
      page.lose();
      return page.log;
    };
    for (let i = 0; i < 3; i += 1) assert.deepEqual(await lose(61000), reload);
    assert.deepEqual(await lose(61000), ["store for webgl2", "replace"]);
    // The reloads on WebGPU count for the WebGL2 page too.
    assert.deepEqual(await lose(1000), []);
    assert.deepEqual(page.alerts, ["The browser stopped the game’s graphics. Reload to go on."]);

    // Some minutes later they no longer do.
    page = { href: "http://localhost/game" };
    for (let i = 0; i < 6; i += 1) assert.deepEqual(await lose(101000), reload);
  } finally {
    Date.now = now;
  }
});

test("the launcher follows the selected canvas on a page with several canvases", async () => {
  const window = new EventTarget();
  const first = new EventTarget();
  const game = new EventTarget();
  const alerts = [];
  let loading = true;
  const document = Object.assign(new EventTarget(), {
    querySelector: () => first,
    querySelectorAll: () => [first, game],
    getElementById: () => ({ remove() { loading = false; } }),
    body: { prepend: el => alerts.push(el) },
    createElement: tag => tag === "canvas" ? { getContext: () => ({ getExtension: () => null }) }
      : { style: {}, setAttribute(name, value) { this[name] = value; } },
  });
  first.getAttribute = () => "wrong canvas";
  game.getAttribute = name => name === "data-amper-error" ? "Game context lost" : null;
  Object.assign(globalThis, { window, document, location: { href: "http://localhost/?amper-backend=webgl2" } });
  const wasm = "data:text/javascript,export default () => window.amper.setCanvas?.(window.game)";
  window.game = game;
  const source = read("scripts/web-launcher.js")
    .replace("import(`./${backend}/${file}`)", `import(${JSON.stringify(wasm)})`);
  const { default: init } = await import(`data:text/javascript,${encodeURIComponent(source)}`);
  await init();
  first.dispatchEvent(new CustomEvent("amper-status", { detail: "failed" }));
  first.dispatchEvent(new Event("webglcontextlost"));
  assert.equal(loading, true);
  assert.equal(alerts.length, 0);
  game.dispatchEvent(new CustomEvent("amper-status", { detail: "intro" }));
  assert.equal(loading, false);
  game.dispatchEvent(new Event("webglcontextlost"));
  assert.equal(alerts.length, 1);
  assert.equal(alerts[0].role, "alert");
  assert.equal(alerts[0].textContent, "Game context lost");
  assert.deepEqual(window.amper.capabilities.reasons, ["device-lost", "forced-webgl2"]);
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

test("automatic recovery keeps WebGL2 after an adapter timeout", async () => {
  const first = await open("http://localhost/game", false, () => new Promise(() => {}));
  first.draw();
  first.lose();
  assert.deepEqual(first.log, ["store for webgl2", "reload"]);
  const next = await open(first.href);
  next.draw();
  assert.equal(next.window.amper.capabilities.backend, "webgl2");
});
