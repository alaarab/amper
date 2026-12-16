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
        const samples = [];
        page.on("console", m => { if (m.type()==="error") console.error(m.text()); });
        page.on("pageerror", e => console.error(e));
        for (let step = 0; step <= 8; step++) {
            const [message] = await Promise.all([
                page.waitForEvent("console", {
                    predicate: m => m.text().startsWith(`Presented ${expected}, step ${step},`),
                    timeout: 90000,
                }),
                step ? page.locator("canvas").click() : page.goto(`${root}/?amper-backend=${backend}`),
            ]);
            console.log(message.text());
            assert.match(message.text(), /49 chunks/);
            assert.match(message.text(), /misses 0$/);
            const payload=Number(message.text().match(/(\d+) GPU payload/)[1]);
            assert(payload > 49*4356 && payload < 3*1024*1024);
            const stats=await page.evaluate(() => {
                const values=window.intervals.splice(0).sort((a,b)=>a-b);
                return {wasmBytes: window.terrainMemory(), rafP95:values[Math.floor(values.length*.95)],heap:performance.memory.usedJSHeapSize};
            });
            samples.push({step, validationErrors:errors.slice(), ...stats, report:message.text()});
            console.log(stats);
            await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
            await page.screenshot({path: `${output}/${backend}-${step}.png`});
            assert.deepEqual(errors, []);
        }
        fs.writeFileSync(`${output}/${backend}-frames.json`, JSON.stringify(samples,null,2));
    } finally {
        await browser.close();
    }
}
capture().catch(error => { console.error(error); process.exitCode = 1; });
