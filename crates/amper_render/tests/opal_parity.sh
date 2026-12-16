#!/usr/bin/env bash
# From repo root: bash crates/amper_render/tests/opal_parity.sh
# Requires wasm32-unknown-unknown, wasm-bindgen, playwright-core (in .scratch
# or NODE_PATH), and AMPER_CHROME or Playwright's installed Chromium.
set -euo pipefail
export NODE_PATH="$PWD/.scratch/node_modules${NODE_PATH:+:$NODE_PATH}"
bounded() {
    local deadline=$1 status
    shift
    timeout -k 5s "$deadline" "$@" || {
        status=$?
        if [[ $status == 124 || $status == 137 ]]; then
            echo "Timed out after $deadline running $*" >&2
        fi
        exit "$status"
    }
}
for i in $(seq 1 2); do
    backend=webgpu
    if [[ $i == 2 ]]; then backend=webgl2; fi
    out=".scratch/opal-parity/$backend"
    mkdir -p "$out"
    bounded 1200s cargo build \
        -p amper_render --target wasm32-unknown-unknown --test opal_parity \
        --features "$backend" --message-format=json-render-diagnostics > "$out/build.jsonl"
    wasm=$(bounded 10s node -e '
        const entries = require("fs").readFileSync(process.argv[1],"utf8").trim().split("\n").filter(line => line.startsWith("{")).map(JSON.parse);
        const file = entries.find(e => e.reason === "compiler-artifact" && e.target.name === "opal_parity")?.executable;
        if (!file) throw Error("missing opal_parity wasm artifact");
        console.log(file);
    ' "$out/build.jsonl")
    bounded 120s wasm-bindgen --target web --out-name opal --out-dir "$out" "$wasm"
done

bounded 240s node <<'JS'
const { chromium } = require("playwright-core");
(async () => {
    const browser = await chromium.launch({
        timeout: 30000,
        executablePath: process.env.AMPER_CHROME,
        args: ["--enable-unsafe-webgpu", "--enable-unsafe-swiftshader", "--use-angle=swiftshader",
               "--enable-features=Vulkan", "--use-vulkan=swiftshader"],
    });
    try {
        const page = await browser.newPage();
        const errors = [];
        page.on("pageerror", e => errors.push(e.message));
        page.on("console", m => {
            if (m.type() === "error" || /validation error/i.test(m.text())) errors.push(m.text());
        });
        // Serve the two generated modules on a secure loopback origin without a server.
        await page.route("http://127.0.0.1/**", route => {
            const path = new URL(route.request().url()).pathname;
            if (path === "/") return route.fulfill({contentType:"text/html", body:"<!doctype html><body>"});
            if (!/^\/(webgpu|webgl2)\/[\w./-]+\.(js|wasm)$/.test(path)) return route.abort();
            return route.fulfill({path: ".scratch/opal-parity" + path,
                contentType: path.endsWith(".js") ? "text/javascript" : "application/wasm"});
        });
        await page.goto("http://127.0.0.1/", {timeout: 15000});
        const report = await page.evaluate(async () => {
            const gpu = await import("/webgpu/opal.js");
            const gl = await import("/webgl2/opal.js");
            await gpu.default();
            await gl.default();
            const canvas = () => document.body.appendChild(document.createElement("canvas"));
            const results = [];
            for (const staged of [0, 1, 2]) {
                const a = await gpu.render(canvas(), staged);
                const b = await gl.render(canvas(), staged);
                results.push((["", "Staged ", "Instances "][staged]) + gpu.compare(a, b));
            }
            return results.join("\n");
        });
        if (errors.length) throw Error(errors.join("\n"));
        console.log(report);
    } finally {
        await browser.close();
    }
})().catch(e => { console.error(e); process.exitCode = 1; });
JS
