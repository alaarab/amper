// Exported as <example>.js so pages can also load a standalone bindgen build.
const file = new URL(import.meta.url).pathname.split("/").pop();
const amper = window.amper ??= {};
const url = new URL(location.href);
const retryKey = "amper-retry";
// Marks a page that reloaded itself after its device was lost, with the times when it did.
const resumedKey = "amper-resumed";
// How long such a page has to run before it may reload itself again, in milliseconds.
const settled = 60000;
// So many of these reloads are allowed in so many milliseconds, whatever the reason for each.
const most = 3;
const within = 300000;
// A loss this soon after the page came back into view counts as one in a hidden page, in milliseconds.
const waking = 5000;
const stopped = "The browser stopped the game’s graphics. Reload to go on.";
const failures = ["adapter-failed", "device-failed", "device-lost", "render-failed", "device-timeout"];
let restarting = false;

// Sets a value in the query of `address`, or removes it. `searchParams` would write the rest of the
// query anew, with `+` for `%20`, and a store that signs its addresses could refuse the page.
function mark(address, key, value) {
    const query = address.search ? address.search.slice(1).split("&") : [];
    const kept = query.filter(part => part.split("=")[0] !== key);
    address.search = (value === undefined ? kept : [...kept, `${key}=${value}`]).join("&");
}

// Report capability limits, independent of which effects the scene requests.
function report(backend, tier, reasons) {
    const disabled = {};
    if (tier === "medium" || tier === "low") {
        disabled.gradingLut = disabled.volumetricFog = "requires-high";
    }
    if (backend === "webgl2") {
        disabled.gpuParticles = disabled.localShadows = disabled.particleCollision = disabled.terrainDetail = "webgl2";
        disabled.contactShadows = disabled.pcss = disabled.ssr = "webgl2";
        disabled.realtimeGi = disabled.taa = disabled.motionBlur = "webgl2";
        disabled.materialLobes = disabled.probeRefresh = "webgl2";
        disabled.gtao = "uses-ssao";
        disabled.ssgi = "requires-gtao";
    }
    if (tier === "low") {
        disabled.realtimeGi = disabled.materialLobes = "low";
        disabled.bloom = disabled.localShadows = disabled.particleCollision = disabled.terrainDetail = "low";
        disabled.autoExposure = disabled.contactShadows = disabled.gtao = disabled.pcss = disabled.ssao = "low";
        disabled.ssgi = "requires-gtao";
    }
    const disabledEffects = Object.fromEntries(Object.keys(disabled).sort().map(k => [k, disabled[k]]));
    const capabilities = { backend, disabledEffects, reasons: [...reasons].sort(), tier };
    if (JSON.stringify(capabilities) !== JSON.stringify(amper.capabilities)) {
        amper.capabilities = capabilities;
        console.info(JSON.stringify(capabilities));
    }
}

function stop(message, reasons) {
    restarting = true;
    document.getElementById("status")?.remove();
    report("none", "none", reasons);
    const error = document.createElement("p");
    error.setAttribute("role", "alert");
    error.style.cssText = "position:fixed;inset:1rem 1rem auto;z-index:2147483647;background:#142332;color:white;padding:1rem;font:16px/1.5 system-ui;margin:0 auto;max-width:36rem;max-height:75vh;overflow:auto;border:2px solid #ffc670";
    error.textContent = message;
    document.body.prepend(error);
    return new Error(message);
}

// The WebGPU build uses fixed-width SIMD and the WebGL2 build does not. This
// module splats an i32 into a vector and counts its bits.
function hasSimd() {
    return WebAssembly.validate(new Uint8Array([
        0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 123, 3, 2, 1, 0,
        10, 10, 1, 8, 0, 65, 0, 253, 15, 253, 98, 11,
    ]));
}

async function probe() {
    let timer;
    try {
        const gpu = navigator.gpu;
        if (!gpu) return "webgpu-unavailable";
        const adapter = await Promise.race([
            gpu.requestAdapter({powerPreference: "high-performance"}),
            new Promise(resolve => { timer = setTimeout(() => resolve(false), 5000); }),
        ]);
        if (adapter === false) return "adapter-timeout";
        if (file === "reference.js" && adapter?.info) {
            const {vendor, architecture, device, description} = adapter.info;
            amper.probeAdapter = {vendor, architecture, device, description};
        }
        return adapter ? null : "adapter-unavailable";
    } catch {
        return "adapter-failed";
    } finally {
        clearTimeout(timer);
    }
}

// online_flow uses the live binding after awaiting init().
export let Guest;
export default async function init() {
    if (typeof fetch !== "function" || typeof WebAssembly !== "object") {
        const missing = [];
        if (typeof fetch !== "function") missing.push("fetch-unavailable");
        if (typeof WebAssembly !== "object") missing.push("wasm-unavailable");
        const names = missing.map(key => key === "fetch-unavailable" ? "Fetch" : "WebAssembly");
        throw stop(`Enable ${names.join(" and ")} or update your browser.`, missing);
    }
    const retry = url.searchParams.get(retryKey);
    const retried = failures.includes(retry) || ["adapter-timeout", "adapter-unavailable", "webgpu-unavailable", "simd-unavailable"].includes(retry);
    const times = url.searchParams.get(resumedKey);
    const resumed = times !== null;
    const recent = () => (times ?? "").split(".").filter(time => Date.now() - time < within);
    if (retried) mark(url, retryKey);
    if (resumed) mark(url, resumedKey);
    // A reload by hand starts afresh.
    if (retried || resumed) history.replaceState(history.state, "", url);
    let reason = retry;
    if (!retried) {
        reason = url.searchParams.get("amper-backend") === "webgl2" ? "forced-webgl2"
            : hasSimd() ? await probe() : "simd-unavailable";
    }
    const backend = reason ? "webgl2" : "webgpu";
    const reasons = reason ? [reason] : [];
    if (reason) {
        try {
            const gl = document.createElement("canvas").getContext("webgl2");
            if (!gl) throw new Error("No WebGL2 context");
            gl.getExtension("WEBGL_lose_context")?.loseContext();
        } catch {
            throw stop("Enable WebGL2 or use a WebGPU browser.", [...reasons, "webgl2-unavailable"]);
        }
    }

    // When the first scene was drawn.
    let ranSince = null;
    // When the page last came back into view. The browser may tell of a loss only then.
    let shownAt = -Infinity;
    document.addEventListener("visibilitychange", () => {
        if (!document.hidden) shownAt = Date.now();
    });
    const asleep = () => document.hidden || Date.now() - shownAt < waking;
    // A hidden page waits before it goes away, or the next one could lose its device as well.
    const whenVisible = go => {
        const look = () => {
            if (document.hidden) return;
            document.removeEventListener("visibilitychange", look);
            go();
        };
        document.addEventListener("visibilitychange", look);
        look();
    };
    // Listeners run before the page goes away, so a game can store what it must not lose.
    const announce = (event, next) =>
        window.dispatchEvent(new CustomEvent("amper-restart", {detail: {reason: event, backend: next}}));
    // The browser took the device of a game that ran, often while its tab was hidden. The same
    // page works again after a reload.
    const resume = event => {
        restarting = true;
        announce(event, backend);
        whenVisible(() => {
            const next = new URL(location.href);
            mark(next, resumedKey, [...recent(), Date.now()].join("."));
            if (reason && reason !== "forced-webgl2") mark(next, retryKey, reason);
            try {
                history.replaceState(history.state, "", next);
            } catch {
                // Some embedded pages may not change their address. Without the mark nothing would
                // count the reloads.
                stop(stopped, [...reasons, event]);
                return;
            }
            location.reload();
        });
    };

    let timer;
    amper.graphics = event => {
        if (restarting) return;
        if (event === "startup-panic") {
            if (amper.capabilities) return;
            event = "render-failed";
        }
        clearTimeout(timer);
        if (event === "device-ready") return;
        if (event === "requesting-device") {
            timer = setTimeout(() => amper.graphics("device-timeout"), 30000);
        } else if (event === "out-of-memory") {
            // Keep the shell's reload prompt visible when the frame loop exits.
            restarting = true;
            document.getElementById("status")?.remove();
            report("none", "none", [...reasons, event]);
        } else if (event === "world-failed") {
            stop("Could not load terrain. Check the exported world directory.", [...reasons, event]);
        } else if (!failures.includes(event)) {
            ranSince ??= Date.now();
            report(backend, event === "Mobile" ? "low" : event.toLowerCase(), reasons);
        } else if (event === "device-lost" && ranSince !== null && recent().length < most
            && (!resumed || Date.now() - ranSince >= settled || asleep())) {
            // A loss in a hidden page says nothing about the device, so only `most` limits it.
            resume(event);
        } else if (backend === "webgpu") {
            // A canvas cannot change context type. Tear down the old wasm event loop too.
            restarting = true;
            const next = new URL(location.href);
            mark(next, retryKey, event);
            if (resumed) mark(next, resumedKey, times);
            announce(event, "webgl2");
            const leave = () => location.replace(next);
            if (event === "device-lost") whenVisible(leave);
            else leave();
        } else {
            const detail = canvas?.getAttribute("data-amper-error");
            const message = event === "device-lost" ? stopped
                : "WebGL2 failed. Check hardware acceleration and reload.";
            stop(detail || message, [...reasons, event]);
        }
    };
    let canvas;
    const onStatus = ({detail}) => {
        if (detail === "intro") {
            document.getElementById("status")?.remove();
        }
        if (detail === "failed" || detail === "not-presenting") amper.graphics("render-failed");
    };
    const onLoss = () => amper.graphics("device-lost");
    amper.setCanvas = selected => {
        if (canvas === selected) return;
        canvas?.removeEventListener("amper-status", onStatus);
        canvas?.removeEventListener("webglcontextlost", onLoss);
        canvas = selected;
        canvas.addEventListener("amper-status", onStatus);
        if (backend === "webgl2") canvas.addEventListener("webglcontextlost", onLoss);
    };
    // Standalone renderer examples have one canvas and no window shell.
    const canvases = document.querySelectorAll("canvas");
    if (canvases.length === 1) amper.setCanvas(canvases[0]);
    const loading = setTimeout(() => {
        if (!restarting) stop("Game download timed out. Check your connection and reload.", [...reasons, "bundle-timeout"]);
    }, 120000);
    try {
        const module = await import(`./${backend}/${file}`);
        if (restarting) throw new Error("Launch cancelled");
        Guest = module.Guest;
        return await module.default();
    } catch (error) {
        if (!restarting) {
            clearTimeout(timer);
            stop("Could not load the game. Check the exported JavaScript and wasm files.", [...reasons, "bundle-failed"]);
        }
        throw error;
    } finally {
        clearTimeout(loading);
    }
}
