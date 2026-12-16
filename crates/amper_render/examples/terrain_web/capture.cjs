// Run once for each backend against the launcher from the book.
const { chromium } = require("playwright-core");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const [backend, root = "http://127.0.0.1:8000", output = ".scratch"] = process.argv.slice(2);
const expected = {webgpu: "BrowserWebGpu", webgl2: "Gl"}[backend];
assert(expected);
fs.mkdirSync(output, {recursive: true});

async function capture() {
    const browser = await chromium.launch({
        executablePath: process.env.AMPER_CHROME,
        args: ["--enable-unsafe-webgpu", "--enable-unsafe-swiftshader", "--use-angle=swiftshader",
               "--enable-features=Vulkan", "--use-vulkan=swiftshader"],
    });
    try {
        const page = await browser.newPage({viewport: {width: 768, height: 768}});
        const errors = [];
        page.on("pageerror", e => errors.push(e.message));
        page.on("console", m => {
            if (m.type() === "error" || /validation error/i.test(m.text())) errors.push(m.text());
        });
        const counts = [];
        for (let step = 0; step <= 8; step++) {
            const [message] = await Promise.all([
                page.waitForEvent("console", {
                    predicate: m => m.text().startsWith(`Presented ${expected}, step ${step},`),
                    timeout: 45000,
                }),
                step ? page.locator("canvas").click() : page.goto(`${root}/?amper-backend=${backend}`),
            ]);
            console.log(message.text());
            const lod = JSON.parse(message.text().match(/LOD (\[[^\]]+\])/)[1]);
            counts.push(lod);
            await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
            await page.screenshot({path: `${output}/${backend}-${step}.png`});
            assert.deepEqual(errors, []);
        }
        assert(counts[0][2] === 0 && counts.at(-1)[2] > 0, "coarse LOD never entered view");
        fs.writeFileSync(`${output}/${backend}-lod.json`, JSON.stringify(counts));
        assert(counts[0][0] > counts.at(-1)[0] && counts[0][1] < counts.at(-1)[1],
               "Expected the camera to move chunks from fine to medium detail");
    } finally {
        await browser.close();
    }
}
capture().catch(error => { console.error(error); process.exitCode = 1; });
