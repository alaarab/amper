// Launcher rules without a browser or an export. Run with: node --test ci/browser/launcher_tests.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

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
