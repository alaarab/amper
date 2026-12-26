// Run against a scripts/web terrain_web export. No external server required.
const assert = require("node:assert/strict");
const path = require("node:path");
const {chromium} = require("playwright-core");
const snapshots = require("./launcher.json");

async function check(browser, name, snapshot, site, client = false) {
    const page = await browser.newPage();
    const downloads = [];
    const logs = [];
    page.on("console", message => logs.push(message.text()));
    await page.route("http://localhost/**", route => {
        const file = new URL(route.request().url()).pathname.slice(1) || "index.html";
        if (file.endsWith(".wasm")) downloads.push(file.split("/")[0]);
        if (name === "bundle" && file.startsWith("webgpu/")) return route.abort();
        return route.fulfill({path: path.join(site, file)});
    });
    await page.addInitScript(mode => {
        if (mode === "getter") {
            Object.defineProperty(navigator, "gpu", {get() { throw new Error("blocked"); }});
        } else if (mode === "wasm") {
            window.WebAssembly = undefined;
        } else if (mode === "simd") {
            WebAssembly.validate = () => false;
        } else if (mode === "shell") {
            const request = GPUAdapter.prototype.requestDevice;
            GPUAdapter.prototype.requestDevice = async function(options) {
                const device = await request.call(this, options);
                setTimeout(() => document.querySelector("canvas").dispatchEvent(
                    new CustomEvent("amper-status", {detail: "failed"})), 0);
                return device;
            };
        } else if (mode === "fetch") {
            window.fetch = undefined;
        } else if (mode === "adapter" || mode === "timeout") {
            navigator.gpu.requestAdapter = () => mode === "timeout" ? new Promise(() => {}) : Promise.reject();
        } else if (mode === "render") {
            GPUCanvasContext.prototype.configure = () => { throw new Error("forced configuration failure"); };
        } else if (["missing", "none", "throwing"].includes(mode)) {
            Object.defineProperty(navigator, "gpu", {value: undefined});
            if (mode === "throwing") HTMLCanvasElement.prototype.getContext = () => { throw new Error(); };
            if (mode === "none") HTMLCanvasElement.prototype.getContext = () => null;
        } else if (mode === "reject") {
            GPUAdapter.prototype.requestDevice = () => Promise.reject(new Error("forced rejection"));
        } else if (mode === "lost") {
            const request = GPUAdapter.prototype.requestDevice;
            GPUAdapter.prototype.requestDevice = async function(options) {
                return window.testDevice = await request.call(this, options);
            };
        }
    }, name);
    try {
        const hash = name === "mobile" ? "#low" : "#high";
        const url = "http://localhost/?keep=1" + (name === "forced" ? "&amper-backend=webgl2" : "") + hash;
        await page.goto(url);
        if (name === "lost") {
            const high = () => page.waitForFunction(() => window.amper?.capabilities?.tier === "high");
            await high();
            // The first loss reloads the page on WebGPU, a second one at once falls back.
            await Promise.all([page.waitForEvent("load"), page.evaluate(() => { window.testDevice.destroy(); })]);
            await high();
            await page.evaluate(() => { window.testDevice.destroy(); });
        }
        await page.waitForFunction(tier => window.amper?.capabilities?.tier === tier, snapshot.tier);
        const json = await page.evaluate(() => JSON.stringify(window.amper.capabilities));
        assert.equal(json, JSON.stringify(snapshot));
        assert(logs.includes(json));
        assert.equal(page.url(), url);
        const retry = ["reject", "lost", "render", "shell"].includes(name);
        if (name === "lost") assert.equal(downloads.shift(), "webgpu");
        assert.deepEqual(downloads, snapshot.backend === "none" ? [] : retry ? ["webgpu", "webgl2"] : [snapshot.backend]);
        if (snapshot.backend === "none") {
            const alert = page.getByRole("alert");
            assert(await alert.isVisible());
            assert.equal(await alert.evaluate(el => getComputedStyle(el).backgroundColor), "rgb(20, 35, 50)");
            assert.equal(await alert.evaluate(el => getComputedStyle(el).color), "rgb(255, 255, 255)");
        } else if (client) {
            const status = snapshot.backend === "webgpu" ? "presenting" : "unchecked";
            await page.locator(`canvas[data-amper-status="${status}"]`).waitFor();
        } else {
            const adapter = snapshot.backend === "webgpu" ? "BrowserWebGpu" : "Gl";
            assert(logs.some(line => line.includes("Presented " + adapter)), "missing first frame");
        }
        console.log("PASS", client ? "lit_scene" : "terrain_web", name);
    } catch (error) {
        console.error(name, logs.slice(-6));
        throw error;
    } finally {
        await page.close();
    }
}

async function run() {
    const browser = await chromium.launch({
        executablePath: process.env.AMPER_CHROME,
        args: ["--enable-unsafe-webgpu", "--enable-unsafe-swiftshader", "--use-angle=swiftshader",
               "--enable-features=Vulkan", "--use-vulkan=swiftshader"],
    });
    try {
        for (const [name, snapshot] of Object.entries(snapshots)) {
            if (name !== "shell") await check(browser, name, snapshot, process.argv[2]);
        }
        if (process.argv[3]) {
            for (const name of ["high", "forced", "reject", "lost", "shell", "render"]) {
                await check(browser, name, snapshots[name], process.argv[3], true);
            }
        }
    } finally {
        await browser.close();
    }
}
run().catch(error => { console.error(error); process.exitCode = 1; });
