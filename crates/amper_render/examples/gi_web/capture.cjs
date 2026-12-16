// Run from the workspace root after generating the room bake and wasm bundle.
const { chromium } = require("playwright-core");
const fs = require("node:fs");
const assert = require("node:assert/strict");
const path = require("node:path");
async function capture() {
    const browser = await chromium.launch({
        executablePath: process.env.AMPER_CHROME,
        args: ["--enable-unsafe-swiftshader", "--use-angle=swiftshader"],
    });
    try {
        const frames = [];
        for (const baked of [false, true]) {
            const page = await browser.newPage({viewport:{width:1280,height:720}});
            page.on("pageerror", console.error);
            page.on("console", m => console.log(m.text()));
            const probes = baked ? fs.readFileSync(".scratch/probes.gi.json","utf8") : "";
            await page.route("http://localhost/**", route => {
                const name = new URL(route.request().url()).pathname;
                if (name === "/") return route.fulfill({contentType:"text/html",
                    body:`<style>body{margin:0}</style><canvas width="1280" height="720" id="scene"></canvas>
                    <script type="module">import init from './gi_web.js';window.probes=${JSON.stringify(probes)};await init()</script>`});
                const file = path.resolve(".scratch/web", "."+name);
                if (!file.startsWith(path.resolve(".scratch/web")+path.sep)|| !fs.existsSync(file)) return route.abort();
                return route.fulfill({path:file, contentType:name.endsWith(".wasm")?"application/wasm":"text/javascript"});
            });
            await Promise.all([
                page.waitForEvent("console",{predicate:m=>m.text()==="Presented Gl",timeout:45000}),
                page.goto("http://localhost/"),
            ]);
            await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
            frames.push(await page.screenshot({path:`.scratch/webgl-${baked}.png`}));
            await page.close();
        }
        const page = await browser.newPage();
        const stats = await page.evaluate(async images => {
            const ctx = new OffscreenCanvas(1280,720).getContext("2d");
            const data = [];
            for (const base64 of images) {
                const blob = await (await fetch("data:image/png;base64,"+base64)).blob();
                ctx.drawImage(await createImageBitmap(blob),0,0);
                data.push(ctx.getImageData(0,0,1280,720).data);
            }
            const [off,bake,live,direct] = data;
            let change=0, error=0, baseline=0;
            for(let i=0;i<off.length;i++) {
                if(i%4===3)continue;
                change+=Math.abs(bake[i]-off[i]);
                error+=Math.abs((bake[i]-off[i])-(live[i]-direct[i]));
                baseline+=Math.abs(live[i]-direct[i]);
            }
            return [change,error,baseline].map(v=>v/(1280*720*3));
        }, [...frames,fs.readFileSync(".scratch/High-room-1.png"),fs.readFileSync(".scratch/High-room-0.png")].map(buffer=>buffer.toString("base64")));
        console.log("RGB mean baked delta, indirect error, live delta", stats);
        assert(stats[0]>1 && stats[1]<5 && stats[1]<stats[2], "Expected the bake to match the live room");
    } finally {await browser.close();}
}
capture().catch(error=>{console.error(error);process.exitCode=1;});
