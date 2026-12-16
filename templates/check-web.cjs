// Run from a web export with Playwright and Chromium installed.
const assert = require("node:assert/strict");
const { chromium } = require("playwright");

async function check(backend, screenshot) {
    assert.ok(["webgpu", "webgl2"].includes(backend));
    const browser = await chromium.launch({
        executablePath: process.env.CHROME_BIN,
        args: ["--enable-unsafe-webgpu", "--enable-unsafe-swiftshader",
            "--use-angle=swiftshader", "--enable-features=Vulkan", "--use-vulkan=swiftshader"],
    });
    try {
        const page = await browser.newPage({ viewport: { width: 640, height: 360 } });
        const errors = [];
        page.on("pageerror", error => errors.push(error.message));
        page.on("console", message => {
            if (message.text().includes("could not load settings")) errors.push(message.text());
        });
        // Serve only the local export, without a background HTTP server.
        await page.route("**/*", route => {
            const url = new URL(route.request().url());
            const file = url.pathname.slice(1) || "index.html";
            if (url.origin !== "http://localhost" || !/^[\w./-]+$/.test(file)
                    || file.includes("..") || file.startsWith("/") || file === "favicon.ico") {
                return route.abort();
            }
            return route.fulfill({ path: file });
        });
        const query = backend === "webgl2" ? "?amper-backend=webgl2" : "";
        // WebGL2 can report "unchecked" for presentation. Observe a draw
        // on the game canvas before accepting that status.
        if (backend === "webgl2") {
            await page.addInitScript(() => {
                const gl = WebGL2RenderingContext.prototype;
                for (const name of ["drawArrays", "drawElements", "drawArraysInstanced", "drawElementsInstanced"]) {
                    const draw = gl[name];
                    gl[name] = function (...args) {
                        const result = draw.apply(this, args);
                        if (this.canvas.id === "amper") window.gameDrew = true;
                        return result;
                    };
                }
            });
        }
        await page.goto("http://localhost/" + query);
        await page.waitForFunction(() => {
            const status = document.querySelector("#amper")?.dataset.amperStatus;
            return status === "presenting" || (status === "unchecked" && window.gameDrew);
        }, undefined, { timeout: 45000 });
        assert.equal(await page.evaluate(() => window.amper.capabilities.backend), backend);
        assert.deepEqual(errors, []);
        if (screenshot) await page.screenshot({ path: screenshot });
        console.log(backend + " initialized");
    } finally {
        await browser.close();
    }
}

check(process.argv[2], process.argv[3]).catch(error => {
    console.error(error);
    process.exitCode = 1;
});
