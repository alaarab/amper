// Compile the renderer's assembled sources in a fresh browser, without a WebGL fallback.
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtempSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { connect } from "./cdp.mjs";

async function compile(sources) {
  const adapter = await navigator.gpu?.requestAdapter();
  if (!adapter) throw new Error("WebGPU adapter unavailable");
  const device = await adapter.requestDevice();
  const errors = [];
  const lost = device.lost.then(info => { throw new Error("Device lost " + info.message); });
  async function check() {
    for (const [label, code] of sources) {
      device.pushErrorScope("validation");
      const shader = device.createShaderModule({ label, code });
      const info = await shader.getCompilationInfo();
      const error = await device.popErrorScope();
      const messages = info.messages.filter(m => m.type === "error");
      for (const m of messages) errors.push(`${label}:${m.lineNum}:${m.linePos} ${m.message}`);
      if (error && !messages.length) errors.push(label + " " + error.message);
    }
    return errors;
  }
  return Promise.race([lost, check()]);
}

async function run(dir, sources) {
  const page = join(dir, "index.html");
  writeFileSync(page, "<!doctype html><title>WebGPU</title>");
  const browser = spawn(process.env.AMPER_CHROME || "google-chrome", [
    "--headless=new", "--no-first-run", "--remote-debugging-port=0", "--user-data-dir=" + join(dir, "profile"),
    "--enable-unsafe-webgpu", "--enable-unsafe-swiftshader", "--use-angle=swiftshader", "about:blank",
  ], { stdio: ["ignore", "ignore", "pipe"] });
  const exited = once(browser, "exit");
  try {
    const port = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("Browser startup timed out")), 30000);
      browser.stderr.on("data", data => {
        const match = /DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)/.exec(data);
        if (match) resolve(match[1]);
      });
      exited.then(() => reject(new Error("Browser exited before startup")), reject).finally(() => clearTimeout(timer));
    });
    const pages = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
    const tab = pages.find(p => p.type === "page");
    let loaded;
    const ready = new Promise(resolve => { loaded = resolve; });
    const { socket, send } = await connect(tab.webSocketDebuggerUrl, event => {
      if (event.method === "Page.loadEventFired") loaded();
    });
    try {
      await send("Page.enable");
      await send("Page.navigate", { url: pathToFileURL(page).href });
      await Promise.race([ready, new Promise((_, reject) => {
        setTimeout(() => reject(new Error("Test page did not load")), 30000).unref();
      })]);
      const { result, exceptionDetails } = await send("Runtime.evaluate", {
        expression: `(${compile})(${JSON.stringify(sources)})`, awaitPromise: true, returnByValue: true,
      });
      if (exceptionDetails) throw new Error(result.description);
      if (result.value.length) throw new Error(result.value.join("\n"));
      console.log(`WebGPU compiled ${sources.length} assembled shaders`);
    } finally {
      socket.close();
    }
  } finally {
    browser.kill();
    await exited;
  }
}

const dir = mkdtempSync(join(tmpdir(), "amper-webgpu-"));
try {
  execFileSync("cargo", ["test", "--locked", "-p", "amper_render", "--lib", "--", "webgpu_tests::assembled_shaders", "--exact"], {
    stdio: "inherit", env: { ...process.env, AMPER_WEBGPU_DIR: dir },
  });
  const sources = readdirSync(dir).filter(name => name.endsWith(".wgsl"))
    .map(name => [name, readFileSync(join(dir, name), "utf8")]);
  if (!sources.length) throw new Error("No assembled shaders");
  await run(dir, sources);
} finally {
  // A browser process can still finish a profile write just after exit.
  await rm(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
