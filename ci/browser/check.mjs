// Drives the browser_check page in headless Chrome over the DevTools protocol. No npm packages:
// Node's http, child_process, zlib and WebSocket are enough. Started by ci/browser-check.sh.
//
// Every input goes through CDP's Input domain, so the page sees trusted events, as from a player.
import { execFileSync, spawn } from "node:child_process";
import { createServer } from "node:http";
import { readFileSync } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { availableParallelism, loadavg, tmpdir } from "node:os";
import { dirname, extname, join, normalize } from "node:path";
import { inflateSync } from "node:zlib";
import { connect, HANG_GUARD_MS } from "./cdp.mjs";
import { audioRecovery, idleCloseAtDeadline, hiddenInputReleased, keepaliveSpacing, sessionLoadGate, sessionJoin, suspended, resumedFrameFits } from "./measure.mjs";

const args = process.argv.slice(2);
const option = (name) => {
  const at = args.indexOf(name);
  return at < 0 ? undefined : args[at + 1];
};
const site = option("--site");
const chromePath = option("--chrome");
const backend = option("--backend") ?? "webgl2";
const serverPath = option("--server");
// How long the session checks keep the tab hidden.
const hiddenMsDefault = Number(option("--hidden-seconds") ?? 10) * 1000;
// Opt-in measurement: hide the tab for this long instead (Chrome throttles a tab hidden over 5 minutes harder)
// and report the gaps between keepalives. It replaces the ordinary session checks.
const longHiddenMs = Number(option("--long-hidden-seconds") ?? 0) * 1000;
// The long measurement under load. `--long-burn N|auto` runs N busy processes while the tab is hidden (auto:
// one per CPU this process may use). `--long-stall AT:SECONDS[,AT:SECONDS]` has the match server send the seat
// nothing for SECONDS, starting AT seconds into the hidden time. `--long-output FILE` gets the numbers as JSON.
const cpuAllowance = (() => {
  // A container's CPU limit (cgroup v2), which os.availableParallelism() does not see.
  try {
    const [quota, period] = readFileSync("/sys/fs/cgroup/cpu.max", "utf8").trim().split(" ");
    if (quota !== "max") return Number(quota) / Number(period);
  } catch {}
  return availableParallelism();
})();
const longBurn = option("--long-burn") === "auto" ? Math.max(1, Math.ceil(cpuAllowance)) : Number(option("--long-burn") ?? 0);
const longStalls = (option("--long-stall") ?? "").split(",").filter(Boolean).map((entry) => {
  const [at, seconds] = entry.split(":").map(Number);
  return { at, seconds };
});
const longOutput = option("--long-output");
// `--long-tick timer` takes the page's Worker away (`keepaliveWorker=off`), so the keepalive ticks on the page's
// throttled timer alone, as before the transport had a worker.
const longTick = option("--long-tick") ?? "worker";
{
  const usage = (message) => {
    console.error(`browser-check: ${message}`);
    process.exit(2);
  };
  if (!longHiddenMs && (option("--long-burn") || longStalls.length || longOutput)) usage("--long-burn, --long-stall and --long-output need --long-hidden-seconds");
  if (!["worker", "timer"].includes(longTick) || (!longHiddenMs && option("--long-tick"))) usage("--long-tick takes worker or timer, with --long-hidden-seconds");
  if (!Number.isInteger(longBurn) || longBurn < 0) usage(`--long-burn takes a process count or auto, not ${option("--long-burn")}`);
  let free = 0;
  for (const { at, seconds } of longStalls) {
    if (!(at >= free) || !(seconds > 0)) usage(`--long-stall takes AT:SECONDS entries in order, each starting 1 s or more after the one before ends: ${option("--long-stall")}`);
    free = at + seconds + 1;
  }
  // The keepalive that ends the gap across a stall must arrive while the tab is still hidden.
  if (free - 1 > longHiddenMs / 1000) usage(`--long-stall: a stall ends ${free - 1} s in, after the ${longHiddenMs / 1000} s of hidden time`);
}
/** What the long measurement found, per transport: printed, and written to --long-output. */
const longReport = {
  backend, hidden_seconds: longHiddenMs / 1000,
  burn: { processes: longBurn, host_cores: availableParallelism(), cpu_allowance: cpuAllowance },
  tick: longTick, stall_schedule: longStalls, silent_close_seconds: longHiddenMs / 1000 + 600, runs: [],
};
const writeLongReport = async () => {
  if (!longOutput) return;
  await mkdir(dirname(longOutput), { recursive: true });
  await writeFile(longOutput, `${JSON.stringify(longReport, null, 2)}\n`);
};
// Busy processes for --long-burn. Each stops by itself when this script is gone or its time is up, and the
// script kills them when it ends, also on a signal.
const burners = new Set();
const stopBurners = () => {
  for (const burner of burners) burner.kill("SIGKILL");
  burners.clear();
};
if (longBurn) {
  process.on("exit", stopBurners);
  for (const [signal, status] of [["SIGINT", 130], ["SIGTERM", 143], ["SIGHUP", 129]]) process.on(signal, () => process.exit(status));
}
const startBurners = (ms) => {
  const source = `const end = Date.now() + ${ms + 30000}; while (Date.now() < end && process.ppid === ${process.pid}) for (let spin = 0; spin < 2e7; spin++);`;
  for (let at = 0; at < longBurn; at++) burners.add(spawn(process.execPath, ["-e", source], { stdio: "ignore" }));
};
const keep = args.includes("--keep");
// A real GPU instead of SwiftShader: the run records the adapter and fails on a software one.
const hardware = args.includes("--hardware");
// Where the browser profile goes. A Windows Chrome started through WSL interop needs a Windows directory.
const profileRoot = option("--profile-root") ?? tmpdir();
const windowsChrome = /\.exe$/i.test(chromePath ?? "");
const allowed = new Set(
  args.flatMap((arg, at) => (arg === "--allow" ? args[at + 1].split(",") : [])),
);
if (!site || !chromePath) {
  console.error("usage: check.mjs --site DIR --chrome BINARY [--server BINARY] [--backend webgl2|webgpu] [--hidden-seconds N] [--long-hidden-seconds N] [--long-transport webtransport|websocket] [--long-burn N|auto] [--long-stall AT:SECONDS,...] [--long-output FILE] [--long-tick worker|timer] [--allow NAMES] [--keep] [--hardware] [--profile-root DIR]");
  process.exit(2);
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
// On the shared WSL runner, leave headroom for Chrome and the match server.
const waitForHost = sessionLoadGate(0.8 * availableParallelism(), () => loadavg()[0], sleep, console.log);
// While the tab is hidden the match server holds the seat's sends until it has this many keyframes, then sends them
// together: twice the 16 keyframe streams a client reads at once, so a client that closed at that cap fails.
// The match resends its keyframe about every 250 ms to a seat that stops acknowledging, so this takes about 9 s.
const KEYFRAME_BURST = 32;

const peakProcessor = `
  class PeakProbe extends AudioWorkletProcessor {
    process(inputs) {
      let peak = 0;
      for (const channel of inputs[0]) {
        for (const sample of channel) peak = Math.max(peak, Math.abs(sample));
      }
      if (peak > 0.01) {
        this.port.postMessage(peak);
        return false;
      }
      return true;
    }
  }
  registerProcessor("peak-probe", PeakProbe);
`;

// --- Static server. The pack goes out in small delayed chunks so the loader has to stream it. ---
const TYPES = {
  ".html": "text/html", ".js": "text/javascript", ".wasm": "application/wasm",
  ".zpak": "application/octet-stream",
};
const served = { packChunks: 0, packBytes: 0 };
const server = createServer(async (request, response) => {
  const path = normalize(new URL(request.url, "http://localhost").pathname);
  if (path === "/peak-probe.js") {
    response.writeHead(200, { "content-type": "text/javascript" }).end(peakProcessor);
    return;
  }
  const file = join(site, path === "/" ? "index.html" : path);
  try {
    const body = await readFile(file);
    const type = TYPES[extname(file)] ?? "application/octet-stream";
    response.writeHead(200, { "content-type": type, "content-length": body.length, "cache-control": "no-store" });
    if (extname(file) !== ".zpak") {
      response.end(body);
      return;
    }
    for (let at = 0; at < body.length; at += 1024) {
      response.write(body.subarray(at, at + 1024));
      served.packChunks += 1;
      await sleep(4);
    }
    served.packBytes = body.length;
    response.end();
  } catch {
    if (path === "/blank") response.writeHead(200, { "content-type": "text/html" }).end("<!doctype html><title>blank</title>");
    else response.writeHead(path === "/favicon.ico" ? 204 : 404).end();
  }
});
await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
const origin = `http://127.0.0.1:${server.address().port}`;

// --- Chrome ---
const profile = await mkdtemp(join(profileRoot, "amper-browser-check-"));
const profileArgument = windowsChrome ? execFileSync("wslpath", ["-w", profile], { encoding: "utf8" }).trim() : profile;
const flags = [
  "--headless=new", "--no-sandbox", "--no-first-run", "--no-default-browser-check",
  "--disable-background-networking", "--disable-component-update", "--mute-audio",
  // A container's /dev/shm is too small for Chrome's shared memory.
  "--disable-dev-shm-usage",
  `--user-data-dir=${profileArgument}`, "--remote-debugging-port=0", "--window-size=1280,800",
  // The loopback match server has a dev certificate. WebTransport pins its hash; WSS has only the CA store.
  "--ignore-certificate-errors",
  // A page must earn audio with a gesture, as in a player's browser.
  "--autoplay-policy=document-user-activation-required",
  // Software rendering: SwiftShader behind ANGLE for WebGL2, and as the WebGPU adapter. With --hardware
  // the browser picks its own adapter, and the `load` check refuses a software one.
  ...(hardware ? [] : ["--ignore-gpu-blocklist", "--use-angle=swiftshader", "--enable-unsafe-swiftshader"]),
  ...(backend === "webgpu" && !hardware ? ["--enable-unsafe-webgpu"] : []),
  "about:blank",
];
const chrome = spawn(chromePath, flags, { stdio: ["ignore", "ignore", "pipe"] });
let chromeLog = "";
const endpoint = await new Promise((resolve, reject) => {
  const timer = setTimeout(() => reject(new Error(`Chrome gave no DevTools endpoint:\n${chromeLog}`)), 30000);
  chrome.stderr.on("data", (chunk) => {
    chromeLog += chunk;
    const found = /DevTools listening on (ws:\/\/\S+)/.exec(chromeLog);
    if (found) {
      clearTimeout(timer);
      resolve(found[1]);
    }
  });
  chrome.on("exit", (code) => reject(new Error(`Chrome exited with ${code}:\n${chromeLog}`)));
}).catch(async (error) => {
  console.error(`browser-check: ${error.message}`);
  server.close();
  await rm(profile, { recursive: true, force: true });
  process.exit(77);
});

// --- DevTools protocol ---
// Each page error carries the name of the check that was running when it arrived.
const pageErrors = [];
const consoleLines = [];
let running = "startup";
const { socket, send: dispatch } = await connect(endpoint, (message) => {
  const { method, params } = message;
  if (method === "Runtime.exceptionThrown") {
    const detail = params.exceptionDetails;
    pageErrors.push(`${running}: exception: ${detail.exception?.description ?? detail.text}`);
  } else if (method === "Runtime.consoleAPICalled") {
    const text = params.args.map((arg) => arg.value ?? arg.description ?? "").join(" ");
    consoleLines.push(`${params.type}: ${text}`);
    if (params.type === "error" || params.type === "assert") pageErrors.push(`${running}: console.${params.type}: ${text}`);
  } else if (method === "Log.entryAdded" && params.entry.level === "error") {
    pageErrors.push(`${running}: log: ${params.entry.text} ${params.entry.url ?? ""}`);
  }
});
let session;
const send = (method, params, sessionId = session) => dispatch(method, params, sessionId);

const { targetId } = await send("Target.createTarget", { url: "about:blank" }, undefined);
({ sessionId: session } = await send("Target.attachToTarget", { targetId, flatten: true }, undefined));
await send("Page.enable");
await send("Runtime.enable");
await send("Log.enable");
await send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
await send("Browser.grantPermissions", {
  origin, permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
}, undefined);
// Record every AudioContext the page makes and tap what reaches its output.
await send("Page.addScriptToEvaluateOnNewDocument", {
  source: `(() => {
    const Native = window.AudioContext;
    const probe = (window.__audio = { contexts: [], peak: 0, held: [], hold: false, requestedAt: null });
    const connect = AudioNode.prototype.connect;
    const resume = Native.prototype.resume;
    Native.prototype.resume = function () {
      if (probe.requestedAt === null) {
        const state = document.querySelector("#amper")?.getAttribute("data-check");
        if (state) probe.requestedAt = JSON.parse(state).game_time;
      }
      return probe.hold
        ? new Promise((resolve, reject) => probe.held.push(() => resume.call(this).then(resolve, reject)))
        : resume.call(this);
    };
    probe.release = () => {
      probe.hold = false;
      for (const run of probe.held.splice(0)) run();
    };
    probe.capture = async () => {
      probe.peak = 0;
      await Promise.all(probe.contexts.map(async (context) => {
        await (context.__peakModule ??= context.audioWorklet.addModule("/peak-probe.js"));
        const node = (context.__peakNode = new AudioWorkletNode(context, "peak-probe"));
        node.port.onmessage = ({ data }) => {
          if (context.__peakNode === node) probe.peak = Math.max(probe.peak, data);
        };
        context.__tap.connect(node);
        connect.call(node, context.destination);
      }));
    };
    probe.stopCapture = () => {
      for (const context of probe.contexts) {
        const node = context.__peakNode;
        if (!node) continue;
        context.__tap.disconnect(node);
        node.disconnect();
        node.port.close();
        context.__peakNode = null;
      }
    };
    window.AudioContext = class extends Native {
      constructor(...options) {
        super(...options);
        probe.contexts.push(this);
        this.__tap = this.createGain();
      }
    };
    AudioNode.prototype.connect = function (to, ...rest) {
      const tap = to instanceof AudioDestinationNode && to.context.__tap;
      if (tap && this !== tap) connect.call(this, tap);
      return connect.call(this, to, ...rest);
    };
  })();`,
});

await send("Page.addScriptToEvaluateOnNewDocument", {
  source: `(() => {
    const trace = (window.__timing = { shownAt: null, sends: [], wakes: [] });
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) {
        trace.sends = [];
        trace.wakes = [];
      } else trace.shownAt = performance.now();
    });
    if (!new URLSearchParams(location.search).has("keepaliveInterval")) return;
    const send = WebSocket.prototype.send;
    WebSocket.prototype.send = function (body) {
      // The WSS wire uses tag zero for game datagrams. Ignore control frames.
      if (document.hidden && ArrayBuffer.isView(body) && new Uint8Array(body.buffer, body.byteOffset, 1)[0] === 0) {
        trace.sends.push(performance.now());
      }
      send.call(this, body);
    };
    const NativeWorker = window.Worker;
    if (NativeWorker) {
      window.Worker = class extends NativeWorker {
        constructor(...args) {
          super(...args);
          this.addEventListener("message", ({ data }) => {
            if (document.hidden && data === 0) trace.wakes.push([performance.now(), trace.sends.length]);
          });
        }
      };
    }
  })();`,
});

// The measurement counts the workers the page starts and the messages they post it: the transport's keepalive
// ticks come from one.
if (longHiddenMs) {
  await send("Page.addScriptToEvaluateOnNewDocument", {
    source: `(() => {
      const Native = window.Worker;
      const probe = (window.__workers = { started: 0, messages: 0 });
      if (!Native) return;
      window.Worker = class extends Native {
        constructor(...options) {
          super(...options);
          probe.started += 1;
          this.addEventListener("message", () => (probe.messages += 1));
        }
      };
    })();`,
  });
}

const evaluate = async (expression) => {
  const { result, exceptionDetails } = await send("Runtime.evaluate", {
    expression, returnByValue: true, awaitPromise: true,
  });
  if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
  return result.value;
};
const canvasAttribute = (name) => evaluate(`document.querySelector('#amper')?.getAttribute(${JSON.stringify(name)})`);
const state = async () => JSON.parse((await canvasAttribute("data-check")) ?? "null");
const command = (name) => evaluate(`document.querySelector('#amper').setAttribute('data-cmd', ${JSON.stringify(name)})`);
const audio = () => evaluate(`({ states: window.__audio.contexts.map((context) => context.state), peak: window.__audio.peak })`);
const suspendAudio = async () => {
  const result = await evaluate(`(async () => {
    const probe = window.__audio;
    probe.hold = true;
    probe.requestedAt = null;
    const states = await Promise.all(probe.contexts.map(async (context) => {
      await context.suspend();
      return context.state;
    }));
    const started = JSON.parse(document.querySelector("#amper").getAttribute("data-check")).game_time;
    return { states, started };
  })()`);
  expect(suspended(result.states), `the suspend operation left the contexts in ${result.states}`);
  return result.started;
};
const releaseAudio = () => evaluate(`window.__audio.release()`);

class CheckFailed extends Error {}
const expect = (condition, message) => {
  if (!condition) throw new CheckFailed(message);
};
// Polling deadlines diagnose a stalled harness. The checks below measure behavior with the
// browser, mixer or match's own observations.
/** Polls `read` until `done` accepts it, subject to a harness hang guard. */
const until = async (what, read, done, ms = 5000) => {
  const deadline = performance.now() + Math.max(ms, HANG_GUARD_MS);
  let value;
  for (;;) {
    value = await read();
    if (done(value)) return value;
    if (performance.now() > deadline) throw new Error(`hang guard waiting for ${what} (last observation: ${JSON.stringify(value)?.slice(0, 240)})`);
    await sleep(50);
  }
};

const nextFrame = async (what) => {
  const { frames } = await state();
  return until(what, state, (value) => value.frames > frames);
};

// The canvas is 960x540 CSS pixels at the page origin.
const mouse = (type, x, y, extra = {}) => send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1, ...extra });
const click = async (x, y) => {
  await mouse("mouseMoved", x, y, { button: "none" });
  await mouse("mousePressed", x, y, { buttons: 1 });
  await mouse("mouseReleased", x, y);
};
const KEYS = {
  Enter: { code: "Enter", key: "Enter", windowsVirtualKeyCode: 13, text: "\r" },
  Escape: { code: "Escape", key: "Escape", windowsVirtualKeyCode: 27 },
  Tab: { code: "Tab", key: "Tab", windowsVirtualKeyCode: 9 },
  Space: { code: "Space", key: " ", windowsVirtualKeyCode: 32, text: " " },
  F7: { code: "F7", key: "F7", windowsVirtualKeyCode: 118 },
};
const keyOf = (name) =>
  KEYS[name] ?? {
    code: `Key${name.toUpperCase()}`, key: name, text: name,
    windowsVirtualKeyCode: name.toUpperCase().charCodeAt(0),
  };
const keyDown = (name, extra = {}) => {
  const key = keyOf(name);
  return send("Input.dispatchKeyEvent", { type: key.text ? "keyDown" : "rawKeyDown", ...key, ...extra });
};
const keyUp = (name) => {
  const { text, ...key } = keyOf(name);
  return send("Input.dispatchKeyEvent", { type: "keyUp", ...key });
};
const tap = async (name) => {
  await keyDown(name);
  await keyUp(name);
};
/** The centre of a rect the page reports in canvas pixels, as CSS pixels. */
const centre = async ([x, y, width, height]) => {
  const scale = await evaluate(`(() => { const c = document.querySelector('#amper'); return c.getBoundingClientRect().width / c.width; })()`);
  return [(x + width / 2) * scale, (y + height / 2) * scale];
};
const activeElement = () => evaluate(`document.activeElement?.tagName`);

/** Decodes a non-interlaced 8-bit RGB or RGBA PNG to { width, height, at(x, y) }. */
const decodePng = (png) => {
  let at = 8, width, height, channels;
  const data = [];
  while (at < png.length) {
    const length = png.readUInt32BE(at);
    const kind = png.toString("latin1", at + 4, at + 8);
    const body = png.subarray(at + 8, at + 8 + length);
    if (kind === "IHDR") {
      width = body.readUInt32BE(0);
      height = body.readUInt32BE(4);
      channels = { 2: 3, 6: 4 }[body[9]];
      if (body[8] !== 8 || !channels || body[12] !== 0) throw new Error("unsupported screenshot PNG");
    } else if (kind === "IDAT") data.push(body);
    at += 12 + length;
  }
  const raw = inflateSync(Buffer.concat(data));
  const stride = width * channels;
  const pixels = Buffer.alloc(stride * height);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)];
    for (let x = 0; x < stride; x++) {
      const left = x >= channels ? pixels[y * stride + x - channels] : 0;
      const up = y ? pixels[(y - 1) * stride + x] : 0;
      const corner = y && x >= channels ? pixels[(y - 1) * stride + x - channels] : 0;
      const paeth = () => {
        const p = left + up - corner;
        const [a, b, c] = [Math.abs(p - left), Math.abs(p - up), Math.abs(p - corner)];
        return a <= b && a <= c ? left : b <= c ? up : corner;
      };
      const predicted = [0, left, up, (left + up) >> 1, paeth()][filter];
      pixels[y * stride + x] = (raw[y * (stride + 1) + 1 + x] + predicted) & 255;
    }
  }
  return { width, height, at: (x, y) => [...pixels.subarray(y * stride + x * channels, y * stride + x * channels + 3)] };
};
const screenshot = async (name) => {
  const { data } = await send("Page.captureScreenshot", { format: "png", clip: { x: 0, y: 0, width: 960, height: 540, scale: 1 } });
  const png = Buffer.from(data, "base64");
  if (keep) await writeFile(join(site, `${name}.png`), png);
  return decodePng(png);
};
const near = (pixel, colour, tolerance) => pixel.every((value, channel) => Math.abs(value - colour[channel]) <= tolerance);

// --- Checks. Each returns a one-line detail, or throws CheckFailed, or a Skip with the reason. ---
class Skip extends Error {}
const checks = [];
const check = (name, run) => checks.push({ name, run });

if (backend === "webgpu") {
  check("webgpu", async () => {
    // Before any engine code: does this browser keep a WebGPU device at all?
    await send("Page.navigate", { url: `${origin}/blank` });
    await until("the blank document loads", () => evaluate("document.body && document.URL"), (url) => url === `${origin}/blank`);
    const lost = await evaluate(`(async () => {
      const adapter = await navigator.gpu?.requestAdapter();
      if (!adapter) return 'no WebGPU adapter';
      const device = await adapter.requestDevice();
      const started = performance.now();
      const lost = device.lost.then((info) => 'the device was lost ' + Math.round(performance.now() - started)
        + ' ms after creation (' + info.reason + ': ' + info.message + ')');
      // Clear a canvas a few times: presenting is what a software adapter tends not to survive.
      const canvas = document.body.appendChild(document.createElement('canvas'));
      const context = canvas.getContext('webgpu');
      context.configure({ device, format: navigator.gpu.getPreferredCanvasFormat() });
      const present = async () => {
        for (let frame = 0; frame < 5; frame++) {
          const encoder = device.createCommandEncoder();
          encoder.beginRenderPass({ colorAttachments: [{
            view: context.getCurrentTexture().createView(), loadOp: 'clear', storeOp: 'store', clearValue: [0, 0, 0, 1],
          }] }).end();
          device.queue.submit([encoder.finish()]);
          await device.queue.onSubmittedWorkDone();
          await new Promise(requestAnimationFrame);
        }
        return null;
      };
      return Promise.race([lost, present()]);
    })()`);
    if (lost) throw new Skip(`this browser cannot present WebGPU on a page with no engine code: ${lost}`);
    return "a WebGPU device presents to a canvas and stays alive";
  });
}

check("load", async () => {
  // #169: simulate a browser with no element fullscreen API before wasm starts.
  const { identifier } = await send("Page.addScriptToEvaluateOnNewDocument", {
    source: `for (const key of ["fullscreenEnabled", "webkitFullscreenEnabled"])
               Object.defineProperty(document, key, { value: undefined });
             for (const key of ["requestFullscreen", "webkitRequestFullscreen"])
               Object.defineProperty(Element.prototype, key, { value: undefined });`,
  });
  await send("Page.navigate", { url: `${origin}/index.html` });
  const status = await until("the shell reports a presenting canvas", async () => ({
    status: await canvasAttribute("data-amper-status"),
    error: (await canvasAttribute("data-amper-error")) ?? (await canvasAttribute("data-load-error")),
  }), (value) => value.error || ["presenting", "unchecked"].includes(value.status), 90000);
  expect(!status.error, `the page failed to start: ${status.error}`);
  const first = await until("the game presents frames", state, (value) => value?.frames >= 30, 60000);
  const started = Date.now();
  const later = await until("frames keep coming", state, (value) => value.frames >= first.frames + 60, 30000);
  await send("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  const warnings = consoleLines.filter((line) => line.includes("browser fullscreen failed"));
  expect(warnings.length === 1, `expected one fullscreen fallback warning, got ${warnings.length}`);
  const rate = ((later.frames - first.frames) * 1000) / (Date.now() - started);
  const glRenderer = `(() => {
    const gl = document.createElement('canvas').getContext('webgl2');
    const info = gl?.getExtension('WEBGL_debug_renderer_info');
    return info ? gl.getParameter(info.UNMASKED_RENDERER_WEBGL) : String(gl && gl.getParameter(gl.RENDERER));
  })()`;
  // The WebGPU adapter's own fields say little ("nvidia", "lovelace"), so a hardware run adds the GL renderer string.
  const renderer = await evaluate(backend === "webgpu"
    ? `navigator.gpu.requestAdapter().then((adapter) => 'WebGPU ' + [adapter.info.vendor, adapter.info.architecture,
        adapter.info.device, adapter.info.description].filter(Boolean).join(' ')
        + (adapter.info.isFallbackAdapter ? ' (fallback adapter)' : '')${hardware ? ` + ' [' + ${glRenderer} + ']'` : ""})`
    : glRenderer);
  if (hardware) {
    expect(!/swiftshader|llvmpipe|softpipe|basic render|fallback adapter/i.test(renderer),
      `--hardware needs a real GPU, and the browser rendered on ${renderer}`);
  }
  // WebGL2 cannot be read back, so its shell reports "unchecked"; WebGPU must be seen presenting.
  expect(status.status === (backend === "webgpu" ? "presenting" : "unchecked"), `unexpected canvas status ${status.status}`);
  return `status ${status.status}, about ${rate.toFixed(0)} frames/s on ${renderer}`;
});

check("loader", async () => {
  const size = (await stat(join(site, "fixture.zpak"))).size;
  const done = await until("the pack streams to completion", state,
    (value) => value.asset?.complete || value.asset?.error, 30000);
  expect(!done.asset.error, `the loader failed: ${done.asset.error}`);
  expect(served.packBytes === size && served.packChunks > 4,
    `the server sent ${served.packBytes} of ${size} bytes in ${served.packChunks} chunks`);
  expect(done.asset.received === size && done.asset.total === size,
    `progress says ${done.asset.received} of ${done.asset.total}, the pack is ${size} bytes`);
  // The shipped path keeps no CPU copy of streamed texture pixels.
  const settled = await until("the streamed pixels are released", state,
    (value) => value.asset.pixels_released && value.asset.cpu_texture_bytes === 0, 5000);
  // The quad covers x in [-0.35, 0.35] and y in [0, 0.8] of clip space and shows the pack's one colour.
  const image = await until("the streamed texture is on screen", () => screenshot("loader"),
    (shot) => near(shot.at(480, 162), [72, 163, 232], 16), 10000).catch(async (error) => {
    const shot = await screenshot("loader");
    throw new CheckFailed(`the quad's centre is rgb(${shot.at(480, 162)}), expected about rgb(72,163,232); ${error.message.slice(0, 60)}`);
  });
  expect(near(image.at(900, 500), [38, 38, 38], 12), `outside the quad is rgb(${image.at(900, 500)}), expected the dark clear colour`);
  return `${size} bytes in ${served.packChunks} chunks, pixels released (${settled.asset.cpu_texture_bytes} CPU texture bytes), quad rgb(${image.at(480, 162)})`;
});

check("target-light", async () => {
  await command("preview");
  try {
    const { preview } = await until("the lit image has a layout", state, (value) => value.preview?.[2] > 0);
    const [cx, cy] = (await centre(preview)).map(Math.round);
    const [x, y, w, h] = preview;
    const corner = (await centre([x, y, w / 8, h / 8])).map(Math.round);
    // At the centre (0.3 + 0.5) * 0.8 * (1 - 1/4)^2 / 2 = 0.18 linear, or 118 sRGB.
    // Allow four codes for the shallow gradient, filtering and 8-bit rounding.
    const mean = await until("the lit quad appears", async () => {
      const image = await screenshot("target-light");
      let sum = 0;
      for (let row = cy - 8; row < cy + 8; row++) {
        for (let col = cx - 8; col < cx + 8; col++) {
          const [r, g, b] = image.at(col, row);
          sum += r + g + b;
        }
      }
      return { brightness: sum / (16 * 16 * 3), clear: image.at(...corner) };
    }, (sample) => Math.abs(sample.brightness - 38) > 12, 10000);
    expect(Math.abs(mean.brightness - 118) <= 4, `lit target mean is ${mean.brightness.toFixed(2)}, expected 118 ± 4`);
    expect(near(mean.clear, [38, 38, 38], 12), `transparent corner is rgb(${mean.clear}), expected the dark clear colour`);
    return `lit target mean ${mean.brightness.toFixed(2)}, corner rgb(${mean.clear})`;
  } finally {
    await command("end-preview");
    await until("the preview closes", state, (value) => !value.preview);
  }
});

check("audio", async () => {
  const before = await audio();
  expect(!before.states.includes("running"), `audio runs before any gesture: ${before.states}`);
  // A synthetic event is not a gesture and must not start audio.
  // Away from the UI: the shell does take its position.
  await evaluate(`for (const type of ['pointerdown', 'pointerup']) document.querySelector('#amper').dispatchEvent(
    new PointerEvent(type, { pointerType: 'mouse', pointerId: 1, bubbles: true, clientX: 700, clientY: 400 }))`);
  await nextFrame("the game processes the synthetic pointer");
  expect(!(await audio()).states.includes("running"), "an untrusted pointerdown started audio");

  await click(700, 400);
  await until("a trusted click starts WebAudio", audio, (value) => value.states.includes("running"));
  const playAndHear = async (what) => {
    const { audio: before } = await state();
    await until("the previous cue finishes", state, (value) => value.audio.voices === 0);
    await evaluate("window.__audio.capture()");
    try {
      await command("play");
      const { audio: after } = await until(`${what}: the game accepts or refuses the cue`, state,
        ({ audio }) => audio.played > before.played || audio.refused > before.refused);
      expect(after.played === before.played + 1, `${what}: the game refused the cue`);
      return (await until(`${what}: the cue reaches the output`, audio, (value) => value.peak > 0.01)).peak;
    } finally {
      await evaluate("window.__audio.stopCapture()");
    }
  };
  const first = await playAndHear("after unlock");

  // The browser can suspend a context (a backgrounded tab, an interrupted device). Once unlocked, the engine
  // asks it to resume about once a second, and a gesture resumes it at once; either way it must come back.
  await suspendAudio();
  try {
    await tap("z");
  } finally {
    await releaseAudio();
  }
  await until("a suspended context runs again after a trusted key", audio, (value) => value.states.includes("running"));
  const second = await playAndHear("after suspend and resume");
  const stats = (await state()).audio;
  expect(stats.backend_errors === 0 && stats.decode_errors === 0 && stats.refused === 0,
    `audio errors: ${JSON.stringify(stats)}`);
  return `unlocked by a trusted click only, cue peak ${first.toFixed(2)}, running again after a suspend, cue peak ${second.toFixed(2)}`;
});

check("screen-sound", async () => {
  await until("the previous cue finishes", state, (value) => value.audio.voices === 0);
  const { text } = await state();
  await evaluate("window.__audio.capture()");
  try {
    await click(...(await centre(text.button)));
    await until("the send button activates", state, (value) => value.text.sent.length > text.sent.length);
    const { peak } = await until("the screen press cue reaches the output", audio, (value) => value.peak > 0.01);
    return `screen press cue peak ${peak.toFixed(2)}`;
  } finally {
    await evaluate("window.__audio.stopCapture()");
  }
});

const focusField = async () => {
  const { text } = await state();
  expect(text.field, "the text field has no rect");
  await click(...(await centre(text.field)));
  await until("a click on the field starts editing", state, (value) => value.text.editing);
  await until("the hidden input takes the keyboard", activeElement, (tag) => tag === "INPUT");
};
const textIs = (value) => until(`the field reads ${JSON.stringify(value)}`, state, (now) => now.text.value === value);

check("press", async () => {
  // A control that a press focuses must still get the release, and the game must keep the keyboard.
  const pointers = {
    mouse: {
      down: async (x, y) => {
        await mouse("mouseMoved", x, y, { button: "none" });
        await mouse("mousePressed", x, y, { buttons: 1 });
      },
      up: (x, y) => mouse("mouseReleased", x, y),
    },
    touch: {
      down: (x, y) => send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y }] }),
      up: () => send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] }),
    },
  };
  for (const [name, { down, up }] of Object.entries(pointers)) {
    const pressSend = async (what, line) => {
      const { text } = await state();
      const at = await centre(text.button);
      await down(...at);
      // Hold the press over a frame, as a player's does: the engine moves focus before the release.
      await until(`${name}, ${what}: the press leaves the field`, state, (value) => !value.text.editing);
      await nextFrame("the press is held for a frame");
      await up(...at);
      const { text: after } = await until(`${name}, ${what}: Send activates`, state, (value) => value.text.sent.length > text.sent.length);
      expect(after.sent.length === text.sent.length + 1 && after.sent.at(-1) === line,
        `${name}, ${what}: sent ${JSON.stringify(after.sent.slice(text.sent.length))}, expected ${JSON.stringify(line)} once`);
      expect((await activeElement()) === "CANVAS", `${name}, ${what}: the press took the keyboard from the canvas`);
    };
    await focusField();
    await pressSend("nothing typed", "");
    await focusField();
    for (const letter of "ab") await tap(letter);
    await textIs("ab");
    await send("Input.imeSetComposition", { text: "にほ", selectionStart: 2, selectionEnd: 2 });
    await nextFrame("the composition reaches the field");
    await pressSend("composing", "abにほ");
    const { casts } = (await state()).text;
    await tap("q");
    await until(`${name}: Q is a game key after the press`, state, (value) => value.text.casts === casts + 1);
  }
  return "mouse and touch presses on Send activate it once with the whole line, unfinished composition included";
});

check("ime-enter", async () => {
  // Safari ends the composition first and then reports the Enter that accepted the word, marked with key code 229.
  const enter = (keyCode) => evaluate(`document.activeElement.dispatchEvent(
    new KeyboardEvent("keydown", { key: "Enter", code: "Enter", keyCode: ${keyCode}, bubbles: true, cancelable: true }))`);
  await focusField();
  await send("Input.insertText", { text: "日本" });
  await textIs("日本");
  const { sent } = (await state()).text;
  await enter(229);
  await nextFrame("the accepting Enter is handled");
  await nextFrame("the game has seen it");
  expect((await state()).text.sent.length === sent.length, "the Enter that accepts a word sent the line");
  await enter(13);
  await until("the next Enter sends the line", state, (value) => value.text.sent.length === sent.length + 1 && value.text.sent.at(-1) === "日本");
  await tap("Escape");
  await until("Escape leaves the field", state, (value) => !value.text.editing);
  return "the Enter that accepts a word stays in the field; the next one sends";
});

check("text", async () => {
  expect(!(await state()).text.editing, "the field edits before it is focused");
  await focusField();
  const casts = (await state()).text.casts;
  for (const letter of "hiq") await tap(letter);
  await textIs("hiq");
  expect((await state()).text.casts === casts, "typing q fired the game's Q action");

  await tap("Enter");
  await until("Enter sends the line", state, (value) => value.text.sent.at(-1) === "hiq" && value.text.value === "");
  expect((await state()).text.editing, "Enter left the field");

  // Commit in the capture phase of the very same press that moves focus.
  // No redraw can slip between the DOM input event and the canvas pointer event.
  const before = (await state()).text;
  await evaluate(`window.addEventListener("pointerdown", () => {
    const field = document.querySelector("input[data-amper-ime]");
    field.dispatchEvent(new Event("beforeinput"));
    field.value = "final字";
    field.dispatchEvent(new Event("input"));
  }, { capture: true, once: true })`);
  await click(...(await centre(before.button)));
  const submitted = await until("pointer sends the last edit", state, (v) => v.text.sent.length > before.sent.length);
  expect(submitted.text.sent.at(-1) === "final字", "Send lost the edit queued just before the press");
  await nextFrame("check that the change was delivered once");
  expect((await state()).text.changes === before.changes + 1, "missing or repeated browser change");
  await focusField();

  await evaluate(`navigator.clipboard.writeText('pasted é')`);
  await keyDown("v", { modifiers: 2, commands: ["paste"], text: undefined });
  await keyUp("v");
  await textIs("pasted é");

  // Queue a final edit in the same event turn as Tab. The editor will
  // already be blurred when the game reads its bound model.
  await evaluate(`window.addEventListener("keydown", (event) => {
    const field = event.target;
    field.dispatchEvent(new Event("beforeinput"));
    field.value = "pasted é!";
    field.dispatchEvent(new Event("input"));
  }, { capture: true, once: true })`);
  await tap("Tab");
  await until("Tab leaves the field", state, (value) => !value.text.editing);
  await until("the canvas has the keyboard again", activeElement, (tag) => tag === "CANVAS");
  expect((await state()).text.value === "pasted é!", "Tab lost the final edit");
  await tap("q");
  await until("Q is a game key again", state, (value) => value.text.casts === casts + 1);

  await focusField();
  await tap("x");
  await textIs("pasted é!x");
  await tap("Escape");
  await until("Escape leaves the field", state, (value) => !value.text.editing);
  await until("the canvas has the keyboard again", activeElement, (tag) => tag === "CANVAS");
  expect((await state()).text.value === "pasted é!x", "Escape changed the text");
  return `typed, sent with Enter, pasted, left with Tab and Escape; game key quiet while editing`;
});

check("held-key", async () => {
  // #100: a key held for the game while a field takes the keyboard must not stay held.
  await until("no key is held", state, (value) => !value.text.cast_held);
  await keyDown("q");
  await until("Q is held for the game", state, (value) => value.text.cast_held);
  await focusField();
  await keyUp("q");
  await nextFrame("the game processes the key release");
  expect((await state()).text.value === "pasted é!x", `the held key typed into the field: ${(await state()).text.value}`);
  await tap("Escape");
  await until("Escape leaves the field", state, (value) => !value.text.editing);
  await nextFrame("the game updates its held keys");
  expect(!(await state()).text.cast_held, "Q is still held for the game after its key-up went to the hidden input");
  return "a key released while the field had the keyboard is released for the game";
});

check("menu-keys", async () => {
  // An opening menu gives its button the browser's focus. The game's own keys must still arrive.
  const command = (name) => evaluate(`document.querySelector("#amper").setAttribute("data-cmd", "${name}")`);
  const closed = () => until("Enter closes the menu", state, (value) => !value.text.button);
  const open = async () => {
    await command("show");
    await until("the button of the opened menu has the browser's focus", activeElement, (tag) => tag === "BUTTON");
  };
  const canvasFocused = (when) => until(`the canvas has the keyboard ${when}`, activeElement, (tag) => tag === "CANVAS");
  await command("close-on-send");
  await focusField();
  await tap("Tab");
  await canvasFocused("after Tab leaves the field");
  await tap("Enter");
  await closed();
  await open();

  let before = (await state()).text;
  await tap("Enter");
  await until("Enter presses the button", state, (value) => value.text.sent.length > before.sent.length);
  expect((await state()).text.sent.length === before.sent.length + 1, "Enter pressed the button more than once");
  expect((await activeElement()) === "BUTTON", "Enter took the focus from the button");
  await keyDown("q");
  await until("Q is held for the game after Enter", state, (value) => value.text.cast_held);
  await keyUp("q");
  await until("Q is released for the game", state, (value) => !value.text.cast_held);
  expect((await state()).text.casts === before.casts + 1, "one press of Q did not count once");

  // A slider's hidden control is an input, and it passes the game's keys on too.
  await evaluate(`document.querySelector('[id^="amper-node-"][role="slider"]').focus()`);
  await until("the slider has the browser's focus", () => evaluate(`document.activeElement?.getAttribute("role")`), (role) => role === "slider");
  await tap("F7");
  await until("F7 on a slider is a game key", state, (value) => value.text.casts === before.casts + 2);

  // In a text field a function key reaches the game and the field keeps the keyboard.
  await focusField();
  await keyDown("F7");
  await until("F7 in a text field is held for the game", state, (value) => value.text.cast_held);
  await keyUp("F7");
  await until("F7 is released for the game", state, (value) => !value.text.cast_held);
  expect((await state()).text.casts === before.casts + 3, "one press of F7 did not count once");
  expect((await state()).text.editing && (await activeElement()) === "INPUT", "F7 took the keyboard from the text field");

  // Enter on the button closes the menu, so the button that had the focus is gone.
  await command("close-on-send");
  await tap("Tab");
  await canvasFocused("after Tab leaves the field");
  await tap("Enter");
  await closed();
  await open();
  await command("close-on-send");
  await nextFrame("the game reads the command");
  before = (await state()).text;
  await tap("Enter");
  await closed();
  await canvasFocused("after the menu closes");
  await tap("q");
  await until("Q is a game key after the menu closes", state, (value) => value.text.casts === before.casts + 1);
  await command("show");
  await until("the menu is back", state, (value) => value.text.button);
  return "after Enter in a menu, and after Enter closes it, the game's keys still arrive once, from sliders and text fields too";
});

const focusedElement = () => evaluate(`[document.activeElement?.tagName, document.activeElement?.id].join(" ")`);
const canvasFocus = (when) => until(`the canvas has the keyboard ${when}`, activeElement, (tag) => tag === "CANVAS");
const buttonFocus = (when) => until(`a menu button has the browser's focus ${when}`, activeElement, (tag) => tag === "BUTTON");
const menuClosed = () => until("the menu closes", state, ({ text }) => !text.button && !text.confirm);
/** Hides the menu, whatever had the focus, and gives the canvas the keyboard. */
const hideMenu = async (when) => {
  await command("hide");
  await menuClosed();
  await canvasFocus(when);
};
const showMenu = async () => {
  await command("show-send");
  await until("the menu is open", state, ({ text }) => text.button);
};
/** Opens the menu afresh, which gives its button the browser's focus. */
const menuWithFocus = async () => {
  await hideMenu("while the menu is hidden");
  await showMenu();
  await buttonFocus("after the menu opens");
};
/** Presses and releases Q, which must count as one press for the game and not stay held. */
const gameKeyOnce = async (when) => {
  const { casts } = (await state()).text;
  await keyDown("q");
  await until(`Q is held for the game ${when}`, state, ({ text }) => text.cast_held);
  await keyUp("q");
  await until(`Q is released for the game ${when}`, state, ({ text }) => !text.cast_held);
  await nextFrame("a second copy of the key would arrive");
  const after = (await state()).text.casts;
  expect(after === casts + 1, `${when}: one press of Q counted ${after - casts} times`);
};
/** Presses `key` on Send, which must send once. */
const sendOnce = async (key, when) => {
  const { sent } = (await state()).text;
  await tap(key);
  await until(`${key} presses Send ${when}`, state, ({ text }) => text.sent.length > sent.length);
  await nextFrame("a second press would arrive");
  const after = (await state()).text.sent.length;
  expect(after === sent.length + 1, `${when}: ${key} pressed Send ${after - sent.length} times`);
};

check("menu-mirror", async () => {
  await menuWithFocus();
  await evaluate(`(() => {
    const probe = window.__mirror = { button: document.activeElement, reads: 0, writes: 0 };
    const sibling = Object.getOwnPropertyDescriptor(Node.prototype, "nextSibling").get;
    Object.defineProperty(probe.button, "nextSibling", {
      configurable: true,
      get() { probe.reads++; return sibling.call(this); },
    });
    probe.observer = new MutationObserver(records => { probe.writes += records.length; });
    for (const el of document.querySelectorAll('[id^="amper-node-"]')) {
      probe.observer.observe(el, { attributes: true, childList: true });
    }
  })()`);
  await nextFrame("the unchanged menu is mirrored");
  const { reads, writes } = await evaluate(`(() => {
    const { button, observer, reads, writes } = window.__mirror;
    observer.disconnect();
    delete button.nextSibling;
    delete window.__mirror;
    return { reads, writes };
  })()`);
  expect(reads === 0, "the unchanged menu walked its hidden controls");
  expect(writes === 0, `the unchanged menu wrote to its mirror ${writes} times`);

  // A page can reorder the controls without firing a focus or input event.
  await evaluate(`document.activeElement.before(document.querySelector('[id^="amper-node-"][role="slider"]'))`);
  await nextFrame("the menu restores its reading order");
  expect(await evaluate(`document.activeElement.tagName === "BUTTON" &&
    document.activeElement.nextSibling?.getAttribute("role") === "slider"`), "the mirror lost its order or focus");
  return "an unchanged menu leaves its controls alone and repairs their order after a page edit";
});

check("menu-focus", async () => {
  // Space presses a focused button when it comes up, unlike Enter.
  await menuWithFocus();
  await sendOnce("Space", "in a menu");
  expect((await activeElement()) === "BUTTON", "Space took the focus from the button");
  await gameKeyOnce("after Space in a menu");

  // Shift+Tab goes back from the button to the field, which must get the keyboard, and out of it again.
  await menuWithFocus();
  const { casts, value } = (await state()).text;
  const back = async () => {
    await keyDown("Tab", { modifiers: 8 });
    await keyUp("Tab");
  };
  await back();
  await until("Shift+Tab on the button starts editing the field", state, ({ text }) => text.editing);
  await until("the hidden input takes the keyboard", activeElement, (tag) => tag === "INPUT");
  await tap("q");
  await until("the key types into the field", state, ({ text }) => text.value.length > value.length);
  await nextFrame("a second copy of the key would arrive");
  const typed = (await state()).text;
  expect(typed.value.length === value.length + 1 && typed.value.includes("q"), `Q typed ${JSON.stringify(typed.value)} after ${JSON.stringify(value)}`);
  expect(typed.casts === casts, "a key typed into the field reached the game too");
  await back();
  await until("Shift+Tab leaves the field", state, ({ text }) => !text.editing);
  await canvasFocus("after Shift+Tab leaves the field");
  await gameKeyOnce("after Shift+Tab leaves the field");

  // A menu opens from another menu, and gives the focus back when it is answered.
  for (const key of ["Enter", "Space"]) {
    await menuWithFocus();
    await command("open-on-send");
    await nextFrame("the game reads the command");
    const first = await focusedElement();
    const { confirmed } = (await state()).text;
    await sendOnce(key, "to open the second menu");
    await until("the second menu opens", state, ({ text }) => text.confirm);
    await until("the second menu's button has the browser's focus", focusedElement, (at) => at.startsWith("BUTTON") && at !== first);
    const { sent } = (await state()).text;
    await tap(key);
    await until(`${key} answers the second menu`, state, ({ text }) => text.confirmed > confirmed && !text.confirm);
    await nextFrame("the same press would reach the menu below");
    const after = (await state()).text;
    expect(after.confirmed === confirmed + 1, `${key} answered the second menu ${after.confirmed - confirmed} times`);
    expect(after.sent.length === sent.length, `the ${key} that answered the second menu pressed Send below it too`);
    await until("the first menu's button has the browser's focus again", focusedElement, (at) => at === first);
    await gameKeyOnce("after the second menu closes");
  }

  // The menu closes under a focused slider, and under a field being edited.
  await menuWithFocus();
  await evaluate(`document.querySelector('[id^="amper-node-"][role="slider"]').focus()`);
  await nextFrame("the game sees the slider's focus");
  await hideMenu("after the menu closes under a slider");
  await gameKeyOnce("after the menu closes under a slider");
  await showMenu();
  await focusField();
  await hideMenu("after the menu closes under a text field");
  expect(!(await state()).text.editing, "the closed menu's field is still edited");
  await gameKeyOnce("after the menu closes under a text field");

  // A key goes down in one place and comes up in another: the game must not keep it held.
  await keyDown("q");
  await until("Q is held for the game", state, ({ text }) => text.cast_held);
  await showMenu();
  await buttonFocus("after the menu opens with a key held");
  await keyUp("q");
  await until("Q is released after its key-up went to the menu's button", state, ({ text }) => !text.cast_held);
  await gameKeyOnce("after a key was held into the menu");
  await focusField();
  await keyDown("F7");
  await until("F7 in the field is held for the game", state, ({ text }) => text.cast_held);
  await tap("Tab");
  await canvasFocus("after Tab leaves the field with F7 held");
  await keyUp("F7");
  await until("F7 is released after the focus left the field", state, ({ text }) => !text.cast_held);
  await gameKeyOnce("after F7 was held out of the field");
  return "Space, Shift+Tab, a menu over a menu, closing under a slider or field, and keys held across a focus move";
});

check("menu-held-enter", async () => {
  // The browser repeats a held key. One press opens the second menu; its repeats must not answer it.
  await menuWithFocus();
  await command("open-on-send");
  await nextFrame("the game reads the command");
  const first = await focusedElement();
  const before = (await state()).text;
  try {
    await keyDown("Enter");
    await until("Enter opens the second menu", state, ({ text }) => text.confirm);
    await until("the second menu's button has the browser's focus", focusedElement, (at) => at.startsWith("BUTTON") && at !== first);
    for (let repeat = 0; repeat < 3; repeat++) {
      await keyDown("Enter", { autoRepeat: true });
      await nextFrame("the game processes the repeat");
    }
    await nextFrame("the last repeat would act");
    const { confirmed, sent } = (await state()).text;
    expect(confirmed === before.confirmed, "holding Enter answered the menu it had just opened");
    expect(sent.length === before.sent.length + 1, `holding Enter pressed Send ${sent.length - before.sent.length} times`);
  } finally {
    await keyUp("Enter");
  }
  await tap("Enter");
  await until("a new press answers the second menu", state, ({ text }) => text.confirmed === before.confirmed + 1);
  return "repeats of a held Enter do not press the button of the menu it opened";
});

check("menu-tab-return", async () => {
  // Another tab comes in front while a menu button has the keyboard, then goes.
  await menuWithFocus();
  const [hiddenBefore, shownBefore] = await visibility();
  const other = await send("Target.createTarget", { url: "about:blank" }, undefined);
  try {
    await send("Target.activateTarget", { targetId: other.targetId }, undefined);
    await until("the game hears it was hidden", visibility, ([hidden]) => hidden === hiddenBefore + 1);
  } finally {
    await send("Target.activateTarget", { targetId }, undefined);
    await send("Target.closeTarget", { targetId: other.targetId }, undefined);
  }
  await until("the game hears it is shown again", visibility, ([, shown]) => shown === shownBefore + 1);
  await nextFrame("the page draws again");
  await sendOnce("Enter", "after the tab returns");
  await gameKeyOnce("after the tab returns");
  return "a menu keeps the keyboard over a tab switch, and each key arrives once";
});

check("close-keyboard", async () => {
  // A phone player closes the on-screen keyboard; the page must not take it back.
  const empty = [800, 480];
  const { value } = (await state()).text;
  const left = async (how) => {
    await until(`${how} leaves the field`, state, (now) => !now.text.editing);
    await until("the canvas has the keyboard again", activeElement, (tag) => tag === "CANVAS");
    for (let frame = 0; frame < 3; frame++) await nextFrame("the field stays closed");
    expect(!(await state()).text.editing && (await activeElement()) === "CANVAS", `${how}: the keyboard came back`);
    expect((await state()).text.value === value, `${how} changed the text`);
  };
  await focusField();
  await evaluate(`document.activeElement.blur()`);
  await left("closing the keyboard");

  await focusField();
  await send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: empty[0], y: empty[1] }] });
  await send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  await left("a touch on empty space");

  await focusField();
  await click(...empty);
  await nextFrame("the game sees the click");
  await until("a mouse click leaves the field its keyboard", activeElement, (tag) => tag === "INPUT");
  expect((await state()).text.editing, "a mouse click on empty space left the field");
  await tap("Escape");
  await left("Escape");
  return "closing the keyboard or touching empty space stops editing; a mouse click does not";
});

check("audio-typing", async () => {
  await focusField();
  const resumed = await (async () => {
    try {
      const started = await suspendAudio();
      await tap("a");
      await releaseAudio();
      const result = await until("a context suspended while typing runs again", async () => {
        const output = await evaluate(`({
          gameTime: JSON.parse(document.querySelector("#amper").getAttribute("data-check")).game_time,
          requestedAt: window.__audio.requestedAt,
          states: window.__audio.contexts.map((context) => context.state),
        })`);
        const requestDelay = output.requestedAt === null ? null : Math.max(0, output.requestedAt - started);
        return { ...output, verdict: audioRecovery(output.gameTime - started, requestDelay, output.states.includes("running")) };
      }, (value) => value.verdict);
      expect(result.verdict === "running", "the engine did not ask WebAudio to resume within 2 s of published game time");
      return result;
    } finally {
      await releaseAudio();
      await tap("Escape");
      await click(700, 400);
    }
  })();
  return `resumed (${resumed.states})`;
});

check("fullscreen", async () => {
  // Exercise the prefixed API without resizing the test window. Older WebKit returns void.
  const { identifier } = await send("Page.addScriptToEvaluateOnNewDocument", {
    source: `Object.defineProperties(document, {
               fullscreenEnabled: { value: undefined }, webkitFullscreenEnabled: { value: true },
             });
             window.fullscreenCalls = [];
             Element.prototype.requestFullscreen = undefined;
             Element.prototype.webkitRequestFullscreen = function () {
               window.fullscreenCalls.push([this.id, navigator.userActivation.isActive]);
             };`,
  });
  try {
    await send("Page.navigate", { url: `${origin}/index.html?fullscreen` });
    await until("fullscreen page presents", () => evaluate(
      "window.fullscreenCalls && document.querySelector('#amper')?.hasAttribute('data-check')"), Boolean);
    await evaluate(`const canvas = document.querySelector('#amper');
                    canvas.focus();
                    canvas.dispatchEvent(new PointerEvent('pointerup', { pointerType: 'touch' }))`);
    await tap("Escape");
    await send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: 700, y: 400 }] });
    expect(await evaluate("fullscreenCalls.length === 0"), "fullscreen requested before touch release");
    await send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
    expect(await evaluate("fullscreenCalls[0]?.[0] === 'amper' && fullscreenCalls[0][1]"),
      "touch release did not request fullscreen with user activation");
    await click(700, 400);
    expect(await evaluate("fullscreenCalls.length === 1"), "fullscreen requested twice");
    return "one prefixed request on trusted touch release";
  } finally {
    await send("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  }
});

const visibility = async () => ((await canvasAttribute("data-visibility")) ?? "0 0").split(" ").map(Number);

check("hidden-tab", async () => {
  const [hiddenBefore, shownBefore] = await visibility();
  // Another tab in front hides this page, as switching tabs does.
  const other = await send("Target.createTarget", { url: "about:blank" }, undefined);
  const hide = async () => {
    await send("Target.activateTarget", { targetId: other.targetId }, undefined);
    await until("the page is hidden", () => evaluate(`document.visibilityState`), (value) => value === "hidden");
    await until("the game hears it was hidden", visibility, ([hidden]) => hidden === hiddenBefore + 1);
    await sleep(3000);
  };
  await hide().finally(async () => {
    await send("Target.activateTarget", { targetId }, undefined);
    await send("Target.closeTarget", { targetId: other.targetId }, undefined);
  });
  await until("the game hears it is shown again", visibility, ([, shown]) => shown === shownBefore + 1);
  const { resumed_frame: frame } = await until("the first frame after showing", state,
    (value) => value.resumed_frame?.shown === shownBefore + 1);
  const shownAt = await evaluate("window.__timing.shownAt");
  expect(resumedFrameFits(frame, shownAt), `the first restored frame stepped ${frame.dt_ms.toFixed(1)} ms with ${(frame.at_ms - shownAt).toFixed(1)} ms visible`);
  return `first frame stepped ${frame.dt_ms.toFixed(1)} ms after ${(frame.at_ms - shownAt).toFixed(1)} ms visible`;
});

check("page-away-save", async () => {
  // The back/forward cache keeps a page the player left and may drop it without another word, so a save the
  // game asks for as it goes must be stored before the event returns. The events are synthetic: a real
  // navigation would take the page from the checks after this one.
  const go = (type) => evaluate(`(() => {
    window.dispatchEvent(new PageTransitionEvent(${JSON.stringify(type)}, { persisted: true }));
    return JSON.parse(localStorage.getItem("amper-browser-check") ?? "null")?.game?.put_away ?? null;
  })()`);
  const asks = (on) => evaluate(`document.querySelector("#amper").toggleAttribute("data-save-away", ${on})`);
  await asks(true);
  try {
    const first = await go("pagehide");
    expect(first === 1, `leaving the page stored ${first}, expected 1 before the event returned`);
    const again = await go("pagehide");
    expect(again === 1, `a second pagehide with no pageshow between stored ${again}, expected 1`);
    await go("pageshow");
    await nextFrame("the restored page draws again");
    const second = await go("pagehide");
    expect(second === 2, `leaving the page a second time stored ${second}, expected 2`);
  } finally {
    await go("pageshow");
    await asks(false);
  }
  await nextFrame("the restored page draws again");
  return "a save asked for in suspended is stored before pagehide returns, once each time the page goes";
});

check("page-close-save", async () => {
  // A tab of its own, so that it can really be closed. Both tabs share the storage, which this page reads.
  const stored = () => evaluate(`JSON.parse(localStorage.getItem("amper-browser-check") ?? "null")?.game ?? {}`);
  await evaluate(`localStorage.removeItem("amper-browser-check")`);
  const other = await send("Target.createTarget", { url: `${origin}/index.html` }, undefined);
  let open = true;
  try {
    const { sessionId } = await send("Target.attachToTarget", { targetId: other.targetId, flatten: true }, undefined);
    const there = async (expression) =>
      (await send("Runtime.evaluate", { expression, returnByValue: true }, sessionId)).result.value;
    await until("the second tab presents frames",
      () => there(`JSON.parse(document.querySelector("#amper")?.getAttribute("data-check") ?? "null")?.frames ?? 0`),
      (frames) => frames >= 5, 90000);
    await there(`for (const name of ["data-save-hidden", "data-save-away"])
                   document.querySelector("#amper").setAttribute(name, "")`);
    await send("Target.activateTarget", { targetId }, undefined);
    await until("the second tab is hidden", () => there("document.visibilityState"), (value) => value === "hidden");
    const hidden = await until("the save asked for as the tab was hidden", stored, (game) => game.hidden_save === true);
    expect(hidden.put_away === undefined, "hiding the tab counted as leaving it");
    await send("Page.close", {}, sessionId);
    open = false;
    await until("the save asked for as the tab closed", stored, (game) => game.put_away === 1);
  } finally {
    if (open) await send("Target.closeTarget", { targetId: other.targetId }, undefined);
    await send("Target.activateTarget", { targetId }, undefined);
  }
  await nextFrame("this page draws again");
  return "saves asked for as a tab is hidden and as it is closed are both stored";
});

check("start-mark", async () => {
  // The start before this one ended without a picture, and another tab is still loading.
  const key = "amper-browser-check";
  const marks = () => evaluate(`Object.keys(localStorage).filter((name) => name.startsWith("${key}.start.")).sort()`);
  const saved = () => evaluate(`JSON.parse(localStorage.getItem("${key}"))`);
  await until("the first page has taken its mark back", marks, (names) => names.length === 0);
  await evaluate(`(async () => {
    const mark = '[]\\n[{"preset":"high","quality":{},"render_scale":null}]\\n';
    localStorage.removeItem("${key}.drawn");
    localStorage.setItem("${key}", '{"display":{"preset":"high","later":1},"audio":{"music":0.25}}');
    localStorage.setItem("${key}.start.dead", mark);
    localStorage.setItem("${key}.start.live", mark);
    await new Promise((held) => {
      navigator.locks.request("${key}.start.live", () => {
        held();
        return new Promise((release) => (window.__releaseMark = release));
      });
    });
  })()`);
  const other = await send("Target.createTarget", { url: `${origin}/index.html` }, undefined);
  try {
    const { display, audio: sound } = await until("the fallback is saved", saved,
      (settings) => settings.display.preset !== "high", 90000);
    expect(display.preset === "low" && display.later === 1 && sound.music === 0.25,
      `the settings became ${JSON.stringify({ display, sound })}`);
    const left = await until("the second tab has taken its mark back", marks, (names) => names.length === 1);
    expect(left[0] === `${key}.start.live`, `the mark of the running tab is gone, left: ${left}`);
  } finally {
    await send("Target.closeTarget", { targetId: other.targetId }, undefined);
    await send("Target.activateTarget", { targetId }, undefined);
    await evaluate(`window.__releaseMark?.();
      for (const name of ["", ".drawn", ".bak", ".start.dead", ".start.live"]) localStorage.removeItem("${key}" + name);`);
  }
  // A tab that is opened after a crash and closed before anyone looks at it keeps what is known.
  const unseen = await send("Target.createTarget", { url: "about:blank" }, undefined);
  let open = true;
  try {
    const { sessionId } = await send("Target.attachToTarget", { targetId: unseen.targetId, flatten: true }, undefined);
    await send("Target.activateTarget", { targetId }, undefined);
    await evaluate(`localStorage.setItem("${key}.start.dead", '[]\\n[{"preset":"high","quality":{},"render_scale":null}]\\n')`);
    await send("Page.navigate", { url: `${origin}/index.html` }, sessionId);
    await until("the hidden tab has read the mark", marks, (names) => !names.includes(`${key}.start.dead`), 90000);
    const { result } = await send("Runtime.evaluate", { expression: "document.visibilityState", returnByValue: true }, sessionId);
    expect(result.value === "hidden", `the tab was ${result.value}`);
    await send("Page.close", {}, sessionId);
    open = false;
    await sleep(1000);
    const texts = await evaluate(`Object.entries(localStorage).filter(([name]) => name.startsWith("${key}.start.")).map(([, text]) => text)`);
    expect(texts.length === 1 && texts[0].includes('"high"') && texts[0].trim().split("\n").length === 1,
      `the hidden tab left ${JSON.stringify(texts)}`);
  } finally {
    if (open) await send("Target.closeTarget", { targetId: unseen.targetId }, undefined);
    await send("Target.activateTarget", { targetId }, undefined);
    await evaluate(`for (const name of Object.keys(localStorage)) if (name.startsWith("${key}.")) localStorage.removeItem(name);`);
  }
  await nextFrame("this page draws again");
  return "a start after one without a picture falls back to low quality, leaves the mark of a running tab alone, and a hidden tab passes on what it read";
});

/**
 * A match on the loopback server: the seat must survive a hidden tab, and a Leave must arrive before the close.
 * With `intervalMs` the page sets that keepalive interval, and the hidden tab must send at about that rate.
 */
const sessionCheck = (name, transport, keepalive = true, hiddenMs = hiddenMsDefault, intervalMs = 0) => check(name, async () => {
  if (!serverPath) throw new Skip("no match server binary was given (--server)");
  if (!longHiddenMs && process.env.AMPER_WAIT_FOR_BROWSER_HOST === "1") await waitForHost();
  // Errors from earlier checks are theirs: only one raised from here on can end this check's join early.
  const errorsAtStart = pageErrors.length;
  // The long measurement also has the server send control frames throughout, as a busy room does.
  const chatter = hiddenMs === longHiddenMs;
  // The measurement also keeps a silent seat (the match closes one after 5 s otherwise), so a long gap is
  // recorded instead of ending the run, and takes stalls on the server's stdin.
  const long = chatter;
  // Every check with the keepalive also gets a burst of keyframe streams while hidden.
  const burst = keepalive && !long;
  const server = long
    ? spawn(serverPath, ["--serve", "--chatter", "--silent-close", String(longReport.silent_close_seconds), "--stalls"], { stdio: ["pipe", "pipe", "inherit"] })
    : spawn(serverPath, ["--serve", ...(burst ? ["--stalls"] : [])], { stdio: [burst ? "pipe" : "ignore", "pipe", "inherit"] });
  // In the measurement a failed expectation after the hidden time is a finding to report, not a failure:
  // only a broken harness (no join, the server or Chrome gone) fails it.
  // A server that is gone shows as an exit in the wait below, not as a write error here.
  server.stdin?.on("error", () => {});
  const notes = [];
  const finding = long ? (condition, message) => void (condition || notes.push(message)) : expect;
  const events = [];
  let buffer = "";
  server.stdout.on("data", (chunk) => {
    buffer += chunk;
    for (let end; (end = buffer.indexOf("\n")) >= 0; buffer = buffer.slice(end + 1)) {
      events.push({ at: Date.now(), ...JSON.parse(buffer.slice(0, end)) });
    }
  });
  const unit = () => events.findLast((event) => event.event === "unit");
  const burstEnd = () => events.find((event) => event.event === "burst_end");
  const count = (kind) => events.filter((event) => event.event === kind).length;
  const walks = async (what) => {
    // On a fast machine the session is live before the server has printed the unit once.
    const from = await until("the server reports the unit", async () => unit(), Boolean, 6000);
    await until(what, async () => unit(), (now) => now.position[1] !== from.position[1] && now.tick > from.tick, 6000);
  };
  let other;
  try {
    const listening = await until("the match server listens", async () => events.find((event) => event.event === "listening"), Boolean, 15000);
    // A fresh page for every check, marked with the check's name: the join below reads only that document,
    // never the previous check's page (whose session may be closed) or a page not yet loaded.
    await send("Page.navigate", {
      url: `${origin}/index.html?check=${name}&server=127.0.0.1:${listening.port}&certHash=${listening.cert_hash}&transport=${transport}${keepalive ? "" : "&keepalive=off"}${chatter ? `&keepaliveLimit=${hiddenMs / 1000 + 600}` : ""}${long && longTick === "timer" ? "&keepaliveWorker=off" : ""}${intervalMs ? `&keepaliveInterval=${intervalMs}` : ""}`,
    });
    const page = () => evaluate(`({
      check: new URLSearchParams(location.search).get("check"),
      state: JSON.parse(document.querySelector('#amper')?.getAttribute('data-check') ?? 'null'),
    })`);
    const join = (value) => sessionJoin(name, value, pageErrors, errorsAtStart);
    const opened = await until(`the session on the page for ${name} goes live`, page, (value) => join(value) !== null, 30000);
    expect(join(opened) === "live", join(opened));
    const { net } = opened.state;
    expect(net.transport === transport, `the session runs on ${net.transport}, not ${transport}`);

    await click(700, 400);
    await keyDown("w");
    await walks("the server moves the unit while W is held");

    // The page's own 250 ms timer, as the transport's keepalive timer is: its wake times show the throttling.
    if (long) await evaluate(`window.__wakes = []; window.__wakeTimer = setInterval(() => window.__wakes.push(Date.now()), 250); 0`);
    // Hide the tab with W still down.
    other = await send("Target.createTarget", { url: "about:blank" }, undefined);
    await send("Target.activateTarget", { targetId: other.targetId }, undefined);
    await until("the page is hidden", () => evaluate(`document.visibilityState`), (value) => value === "hidden");
    const hiddenAt = Date.now();
    const workersBefore = long ? JSON.parse(await evaluate(`JSON.stringify(window.__workers)`)) : undefined;
    if (!keepalive) {
      // The negative control: with no keepalive the server must give the seat up, as for a client that vanished.
      const dropped = await until("the server closes a silent client", async () => events.find((event) => event.event === "closed"), Boolean, 12000);
      const decision = events.find((event) => event.event === "match_close" && event.conn === dropped.conn);
      expect(dropped.code === 6 && idleCloseAtDeadline(decision),
        `expected idle close on the first step at or beyond 5000 ms of input silence, got code ${dropped.code}, ${JSON.stringify(decision)}`);
      await send("Target.activateTarget", { targetId }, undefined);
      const seen = await until("the page learns it was closed", state, (value) => value.net.state !== "live", 5000);
      expect(seen.net.close_code === 6, `the page reports ${seen.net.state} with close code ${seen.net.close_code}`);
      return `${transport} without the keepalive: closed with code 6, at tick ${decision.tick}, after ${decision.silent_ms} ms of server-measured silence`;
    }
    const hiddenFrame = (await state()).frames;
    const stalls = [];
    let first, last;
    if (long) {
      // Under load, with the stalls at their times; a harness that lost its server or browser stops here.
      const wait = async (until) => {
        for (let left; (left = until - Date.now()) > 0; await sleep(Math.min(left, 500))) {
          if (server.exitCode !== null || server.signalCode) throw new Error(`the match server exited (${server.exitCode ?? server.signalCode}) ${((Date.now() - hiddenAt) / 1000).toFixed(1)} s into the hidden time`);
          if (chrome.exitCode !== null || chrome.signalCode) throw new Error(`Chrome exited ${((Date.now() - hiddenAt) / 1000).toFixed(1)} s into the hidden time`);
        }
      };
      startBurners(hiddenMs);
      try {
        for (const stall of longStalls) {
          await wait(hiddenAt + stall.at * 1000);
          server.stdin.write(`stall ${stall.seconds}\n`);
          stalls.push({ ...stall, asked: Date.now() });
        }
        await wait(hiddenAt + hiddenMs);
      } finally {
        stopBurners();
      }
    } else {
      const marker = unit();
      if (burst) server.stdin.write(`burst ${KEYFRAME_BURST}\n`);
      const close = () => events.find((event) => event.event === "match_close" || event.event === "closed");
      first = await until("the match reports a hidden-tab sample", async () => close() ?? unit(),
        (event) => event && (event.event !== "unit" || event !== marker));
      last = await until("the match completes the hidden-tab observation", async () => close() ?? unit(),
        (event) => event && (event.event !== "unit" ||
          (event.server_ms - first.server_ms >= hiddenMs && event.tick - first.tick >= 330 &&
            (!intervalMs || event.receipts - first.receipts >= 3) &&
            // The burst went out, and the page has had a second of server time with it while still hidden.
            (!burst || (burstEnd() && event.server_ms >= burstEnd().server_ms + 1000)))), hiddenMs + HANG_GUARD_MS);
      expect(last.event === "unit", `the seat closed while hidden: ${JSON.stringify(last)}`);
      expect(hiddenInputReleased(last), `the unit did not settle while hidden: ${JSON.stringify(last)}`);
    }
    const during = events.filter((event) => event.event === "unit" && event.at >= hiddenAt);
    if (!during.length) throw new Error("the match reported no unit samples while hidden");
    const dropped = events.find((event) => event.event === "closed");
    // The longest pause, in each stretch of the hidden time, between keepalives reaching the server and
    // between wakes of the page's timer. Chrome changes its throttling after 1 and after 5 minutes hidden.
    const wakes = long ? [hiddenAt, ...JSON.parse(await evaluate(`clearInterval(window.__wakeTimer); JSON.stringify(window.__wakes)`)).filter((at) => at >= hiddenAt)] : [];
    const stretches = [[0, 60], [60, 300], [300, Infinity]].filter(([from]) => from * 1000 < hiddenMs);
    const windows = [];
    const gaps = stretches.map(([from, to]) => {
      const within = (at) => at - hiddenAt >= from * 1000 && at - hiddenAt < to * 1000;
      const seen = Math.max(0, ...during.filter((event) => within(event.at)).map((event) => Math.max(event.gap_ms, event.silent_ms)));
      const timer = Math.max(0, ...wakes.slice(1).map((at, index) => (within(at) ? at - wakes[index] : 0)));
      windows.push({ from_s: from, to_s: Math.min(to, hiddenMs / 1000), keepalive_gap_ms: seen, timer_gap_ms: timer });
      return `${from / 60}-${Math.min(to, hiddenMs / 1000) / 60} min: keepalive gap ${(seen / 1000).toFixed(2)} s, timer gap ${(timer / 1000).toFixed(2)} s`;
    }).join("; ");
    const refused = events.find((event) => event.event === "chatter_refused");
    if (chatter) console.log(`               ${name}: ${during.at(-1).chatter} control frames (1 KiB each) sent by the end of the hidden time${refused ? `; the server's send was refused after ${refused.sent} (${refused.why})` : ""}`);
    if (long) console.log(`               ${name}: hidden ${hiddenMs / 1000} s; ${gaps}; ${dropped ? `seat closed ${((dropped.at - hiddenAt) / 1000).toFixed(1)} s in with code ${dropped.code}` : "seat kept"}`);
    const run = { name, transport, windows, stalls: [], seat_kept: !dropped, notes };
    if (long) {
      // Which ticks the keepalive had: a worker's messages reached the page while it was hidden, or none did.
      const workers = JSON.parse(await evaluate(`JSON.stringify(window.__workers)`));
      const ticks = workers.messages - workersBefore.messages;
      Object.assign(run, { tick_source: ticks ? "worker" : "page timer", workers_started: workers.started, worker_ticks: ticks });
      console.log(`               ${name}: keepalive ticks from ${ticks ? `a worker (${ticks} messages while hidden, ${(ticks / (hiddenMs / 1000)).toFixed(1)} a second)` : `the page's timer alone (${workers.started} workers started)`}`);
      // Each stall with the longest gap between two keepalives that overlapped it, as the server timed it, and
      // the longest pause of the page's timer over the same time.
      const began = events.filter((event) => event.event === "stall");
      if (began.length !== stalls.length) throw new Error(`the match server started ${began.length} of the ${stalls.length} stalls`);
      const last = during.at(-1);
      stalls.forEach((stall, index) => {
        const from = began[index].at;
        const until = from + stall.seconds * 1000;
        const measured = events.find((event) => event.event === "stall_gap" && event.from_ms === began[index].from_ms);
        // No keepalive came after the stall: the gap is still open, and at least this long.
        const open = !measured || Boolean(measured.open);
        const gap = measured && !measured.open ? measured.gap_ms : Math.max(measured?.gap_ms ?? 0, last.silent_ms);
        const timer = Math.max(0, ...wakes.slice(1).map((at, wake) => (wakes[wake] < until && at > from ? at - wakes[wake] : 0)));
        // The seat survived the stall if its connection was open when the next stall, or the end, came.
        const next = index + 1 < began.length ? began[index + 1].at : hiddenAt + hiddenMs;
        const closed = dropped && dropped.at < next ? dropped : undefined;
        run.stalls.push({
          at_s: stall.at, seconds: stall.seconds, started_s: (from - hiddenAt) / 1000, keepalive_gap_ms: gap, gap_open: open,
          timer_gap_ms: timer, seat_kept: !closed, ...(closed ? { closed_s: (closed.at - hiddenAt) / 1000, close_code: closed.code } : {}),
        });
        console.log(`               ${name}: stall at ${stall.at} s for ${stall.seconds} s: keepalive gap ${open ? "over " : ""}${(gap / 1000).toFixed(2)} s, timer gap ${(timer / 1000).toFixed(2)} s, ${closed ? `seat closed ${((closed.at - hiddenAt) / 1000).toFixed(1)} s in with code ${closed.code}` : "seat kept"}`);
      });
      Object.assign(run, {
        control_frames_sent: last.chatter, datagrams_received: last.datagrams - during[0].datagrams,
        ...(dropped ? { closed_s: (dropped.at - hiddenAt) / 1000, close_code: dropped.code } : {}),
      });
      longReport.runs.push(run);
      await writeLongReport();
    }
    finding(!dropped, `the server closed the connection ${((dropped?.at - hiddenAt) / 1000).toFixed(1)} s into the hidden tab (code ${dropped?.code})`);
    let paced = "";
    if (intervalMs) {
      const { sends, wakes } = await evaluate("window.__timing");
      const cadence = keepaliveSpacing(sends, wakes, intervalMs);
      expect(cadence === null, `WSS keepalive interval ${intervalMs} ms: ${cadence}`);
      paced = `, ${sends.length} hidden WSS sends, ${last.receipts - first.receipts} match receipt samples, ${wakes.length} worker callbacks`;
    }
    const ticks = during.at(-1).tick - during[0].tick;
    if (long) {
      let moved = hiddenAt;
      for (let at = 1; at < during.length; at++) {
        if (during[at].position[1] !== during[at - 1].position[1]) moved = during[at].at;
      }
      Object.assign(run, { server_ticks: ticks, input_neutral_after_s: (moved - hiddenAt) / 1000 });
    }

    const shown = async () => {
    await send("Target.activateTarget", { targetId }, undefined);
    await send("Target.closeTarget", { targetId: other.targetId }, undefined);
    other = undefined;
    await keyUp("w");
    const back = await until("the session is live again when shown", state, (value) => value.net.state !== "live" || value.frames > hiddenFrame, 5000);
    expect(back.net.state === "live", `after the hidden tab the session is ${back.net.state} (close code ${back.net.close_code})`);
    if (chatter) {
      // Every control frame the server sent while the page did not poll arrives, in order.
      const sent = unit().chatter;
      const got = await until("the page reads the control frames held while it was hidden", state, (value) => value.net.chatter >= sent || value.net.state !== "live", 20000);
      expect(got.net.chatter >= sent && got.net.chatter_in_order, `the page read ${got.net.chatter} of ${sent} control frames, in order: ${got.net.chatter_in_order}, session ${got.net.state}`);
      console.log(`               ${name}: the page read all ${sent} control frames in order after it was shown`);
    }
    await keyDown("w");
    await walks("the unit walks again after the tab is shown");
    await keyUp("w");
    expect(count("closed") === 0 && count("joined") === 1, `the seat was not kept: ${count("joined")} joins, ${count("closed")} closes`);

    // An orderly exit: the Leave frame must reach the server before the close does.
    await command("leave");
    const closed = await until("the server sees the connection close", async () => events.find((event) => event.event === "closed"), Boolean, 8000);
    const left = events.findIndex((event) => event.event === "leave");
    expect(left >= 0, `the server saw the close (code ${closed.code}) without the Leave frame`);
    expect(left < events.indexOf(closed), "the Leave frame arrived after the close");
    expect(closed.code === 0, `the close code was ${closed.code}, not 0`);
    };
    // After a measurement what the page does once shown is reported with the rest.
    await shown().catch((error) => {
      if (!long || !(error instanceof CheckFailed)) throw error;
      notes.push(error.message);
    });
    if (long) {
      await writeLongReport();
      for (const note of notes) console.log(`               ${name}: note: ${note}`);
      return `${transport}: measured ${hiddenMs / 1000} s hidden${longBurn ? ` with ${longBurn} busy processes` : ""}${stalls.length ? ` and ${stalls.length} stalls` : ""} (${ticks} server ticks), ${dropped ? "seat closed" : "seat kept"}${notes.length ? `, ${notes.length} note(s)` : ""}`;
    }
    const streams = burst ? `, ${burstEnd().keyframes} keyframe streams at once` : "";
    const gap = during.reduce((max, event) => Math.max(max, event.gap_ms, event.silent_ms), 0);
    return `${transport}: seat kept through ${((last.server_ms - first.server_ms) / 1000).toFixed(1)} s hidden (${ticks} server ticks, longest gap ${gap} ms)${streams}, input released${paced}, walking again when shown; Leave arrived before close code 0`;
  } finally {
    if (other) {
      await send("Target.activateTarget", { targetId }, undefined).catch(() => {});
      await send("Target.closeTarget", { targetId: other.targetId }, undefined).catch(() => {});
    }
    await keyUp("w").catch(() => {});
    server.kill();
  }
});
if (longHiddenMs) {
  // A measurement: only `load` and the measurement itself can fail the run.
  for (const { name } of checks) if (name !== "load" && name !== "webgpu") allowed.add(name);
  allowed.add("console");
  console.log(`               keepalive-long: ${longBurn} busy processes while hidden (${availableParallelism()} cores, CPU allowance ${cpuAllowance}); tick source asked for: ${longTick}; stalls ${longStalls.map(({ at, seconds }) => `${at}:${seconds}`).join(",") || "none"}; the match keeps a silent seat ${longReport.silent_close_seconds} s`);
  // The transport's keepalive limit is raised past the hidden time, or the seat would end at 125 s by design.
  const only = option("--long-transport");
  if (only !== "websocket") sessionCheck("keepalive-long", "webtransport", true, longHiddenMs);
  if (only !== "webtransport") sessionCheck("keepalive-long-wss", "websocket", true, longHiddenMs);
} else {
  sessionCheck("keepalive", "webtransport");
  sessionCheck("keepalive-wss", "websocket");
  sessionCheck("keepalive-off", "webtransport", false);
  sessionCheck("keepalive-off-wss", "websocket", false);
  sessionCheck("keepalive-interval-wss", "websocket", true, Math.max(hiddenMsDefault, 10000), 1000);
}

check("console", async () => {
  expect(pageErrors.length === 0, `${pageErrors.length} page errors: ${pageErrors.slice(0, 5).join(" | ")}`);
  const panics = consoleLines.filter((line) => /panicked|RuntimeError|unreachable/.test(line));
  expect(panics.length === 0, `panic output: ${panics.slice(0, 3).join(" | ")}`);
  return `no console error, exception or panic in ${consoleLines.length} console lines`;
});

let failed = 0;
let excused = 0;
const started = Date.now();
for (const { name, run } of checks) {
  const began = Date.now();
  running = name;
  let verdict, detail;
  try {
    detail = await run();
    verdict = "PASS";
  } catch (error) {
    if (!(error instanceof CheckFailed) && !(error instanceof Skip)) error.message = `harness error: ${error.message}`;
    detail = error.message;
    verdict = error instanceof Skip ? "SKIP" : "FAIL";
    if (allowed.has(name)) {
      verdict += " (allowed)";
      excused += 1;
    } else failed += 1;
  }
  console.log(`${verdict.padEnd(14)} ${name.padEnd(10)} ${((Date.now() - began) / 1000).toFixed(1).padStart(5)} s  ${detail}`);
  if ((name === "load" || name === "webgpu") && verdict !== "PASS") {
    console.log(`${name} did not pass; the remaining checks were not run`);
    break;
  }
}
if (failed && consoleLines.length) console.log(`console tail:\n  ${consoleLines.slice(-15).join("\n  ")}`);
const outcome = failed
  ? `${failed} check(s) failed or skipped`
  : excused ? `passed, with ${excused} allowed failure(s) or skip(s)` : "all checks passed";
console.log(`browser-check (${backend}): ${outcome} in ${((Date.now() - started) / 1000).toFixed(1)} s`);

// A Windows Chrome outlives the interop process that started it unless it is asked to close.
socket.send(JSON.stringify({ id: -1, method: "Browser.close" }));
await Promise.race([new Promise((resolve) => chrome.once("exit", resolve)), sleep(5000)]);
socket.close();
chrome.kill();
server.close();
await sleep(200);
await rm(profile, { recursive: true, force: true }).catch(() => {});
process.exit(failed ? 1 : 0);
