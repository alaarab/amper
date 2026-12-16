// For each backend (webgpu and webgl2), build and capture before switching.
// cargo build -p amper_render --example baked_web --features BACKEND --target wasm32-unknown-unknown
// wasm-bindgen --target web --out-dir DIR TARGET/wasm32-unknown-unknown/debug/examples/baked_web.wasm
// With playwright-core and pngjs on NODE_PATH and AMPER_CHROME set to Chrome, run
// node capture.cjs BACKEND DIR [Mobile|Medium|High]
const { chromium } = require("playwright-core");
const { PNG } = require("pngjs");
const assert = require("node:assert/strict");
const path = require("node:path");
const [backend, dir, preset = backend === "webgl2" ? "Mobile" : "High"] = process.argv.slice(2);
const expected = { webgpu: "BrowserWebGpu", webgl2: "Gl" }[backend];
assert(expected);

async function capture() {
    const browser = await chromium.launch({
        executablePath: process.env.AMPER_CHROME,
        args: ["--enable-unsafe-webgpu", "--enable-unsafe-swiftshader", "--use-angle=swiftshader",
               "--enable-features=Vulkan", "--use-vulkan=swiftshader"],
    });
    try {
        const page = await browser.newPage({ viewport: {width: 128, height: 128} });
        const errors = [];
        page.on("pageerror", e => errors.push(e.message));
        page.on("console", m => {
            if (m.type() === "error" || /validation error/i.test(m.text())) errors.push(m.text());
        });
        await page.route("http://localhost/**", route => {
            const file = new URL(route.request().url()).pathname.slice(1);
            if (file) return route.fulfill({path: path.join(dir, file)});
            return route.fulfill({contentType: "text/html", body:
                '<body style="margin:0"><canvas id="scene" width="128" height="128"></canvas>' +
                '<script type="module">import init from "./baked_web.js"; await init()</script>'});
        });
        let zero, previous = 0;
        for (let i = 0; i < 8; i++) {
            const label = `Presented ${expected} ${i >> 2} ${i % 4}`;
            await Promise.all([
                page.waitForEvent("console", {predicate: m => m.text() === label, timeout: 45000}),
                i ? page.locator("canvas").click() : page.goto("http://localhost/#" + preset),
            ]).catch(e => { throw new Error(errors.join("\n") || e.message); });
            await page.evaluate(() => new Promise(resolve =>
                requestAnimationFrame(() => requestAnimationFrame(resolve))));
            const data = PNG.sync.read(await page.screenshot({
                path: path.join(dir, `${backend}-${i}.png`),
            })).data;
            assert.deepEqual(errors, []);
            if (!(i % 2)) { zero = data; continue; }
            if (i >= 4) { assert(data.equals(zero), "Metal changed"); continue; }
            const delta = (x,y,c) => {
                const offset = (128*y+x)*4+c;
                return data[offset]-zero[offset];
            };
            const other = delta(64,32,1);
            assert(other > 20 && Math.abs(other - delta(64,96,1)) > 8);
            assert(Math.abs(delta(64,32,2)) <= 1 && Math.abs(delta(64,96,2)) <= 1);
            const x = i === 1 ? 32 : 96;
            const red = delta(x,64,0);
            console.log(label, "wall green", delta(64,96,1), "sphere red", red);
            assert(delta(64,96,1) > 20 && Math.abs(delta(64,96,0)) <= 1);
            assert(red > previous + 10 && Math.abs(delta(x,64,1)) <= 1);
            previous = red;
        }
    } finally {
        await browser.close();
    }
}
capture().catch(error => { console.error(error); process.exitCode = 1; });
