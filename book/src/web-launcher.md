# Launch a browser build

1. Install the target and matching CLI from [Browser](browser.md). From the repository root, run
   `bash scripts/web lit_scene .scratch/site`. Choose a fresh directory for each example.
   You can also build `feature_tour`, `reference`, `online_flow`, `practice`, `preview`, `browser_check`,
   `terrain_web` or `stream_web`. The last one generates its world too.
2. Run `python3 -m http.server 8000 --bind 127.0.0.1 --directory .scratch/site`.
   Open <http://localhost:8000/>. Publish the whole directory over HTTPS.
   Keep both backend directories and serve wasm as `application/wasm`.
3. Read `window.amper.capabilities` after the first frame. The console prints the same
   sorted JSON. `backend` names the selected bundle. `tier` is the renderer's effective
   preset (high, medium or low), ui for a page without a scene, or none on failure.
   `disabledEffects` maps unavailable effects to their limits. A scene may leave other
   effects off. `reasons` records why the launcher fell back.
   Medium and WebGL2 support reduced bloom. Low skips bloom. WebGL2 uses CPU particles.
   Low and WebGL2 skip local shadows, particle collision, terrain detail maps,
   real-time GI and material lobes.
   Hide controls flagged by `realtimeGi`, `taa`, `motionBlur`,
   `materialLobes` and `probeRefresh` in `disabledEffects`.
4. Open <http://localhost:8000/?amper-backend=webgl2> to test GL. Normally the page
   checks for WebAssembly SIMD and a WebGPU adapter before downloading wasm. The
   WebGPU build needs both. Without SIMD the page uses the WebGL2 build, which is
   compiled without it, and `reasons` lists `simd-unavailable`. If device creation fails or
   the device is lost before the first scene, the page starts over once on GL. Reload manually
   to try WebGPU again. A browser can also take the device from a game that ran, often on a
   phone while the tab is hidden. Then the page reloads on the same backend, as soon as it is
   visible. This includes WebGL2 chosen after an adapter timeout. A manual reload checks again.
   If it loses the device again within a minute while the player looks, or for the
   fourth time in five minutes, it starts over on GL, and a GL page stops with a message.
   Unsaved game state is lost each time.
   See [Save before the restart](#save-before-the-restart).
   If the device reports that it ran out of graphics memory, drawing stops and the page offers
   a reload. Close other tabs first to free memory.
5. To check the snapshots, export `terrain_web` to `.scratch/valley`.
   Install `playwright-core` under `.scratch` with npm. Set `AMPER_CHROME` to a Chromium
   executable with SwiftShader. Run
   `NODE_PATH="$PWD/.scratch/node_modules" node ci/browser/launcher.cjs .scratch/valley .scratch/site` to check both terrain and the lit scene.

## Save before the restart

The page sends `amper-restart` to `window` before it starts over on GL or reloads after a lost device.
`detail.reason` is the failure, such as `device-lost`, and `detail.backend` is the backend that comes next,
`webgpu` or `webgl2`.

```js
window.addEventListener("amper-restart", ({detail}) => {
  sessionStorage.setItem("resume", JSON.stringify({reason: detail.reason, level: currentLevel}));
});
```

A visible page goes away when the listeners return, so finish the work there. A hidden one stays until the player
comes back, and the event is not sent again. `localStorage` and `sessionStorage` are safe.
A promise is not awaited. The game may be in the middle of a frame, so read data you already keep in JavaScript
instead of calling into the wasm module.

After a restart on GL the reason is in `window.amper.capabilities.reasons`. The launcher rule has a test that needs
no browser: `node --test ci/browser/launcher_tests.mjs`.

## Troubleshoot a launch

1. For `bundle-failed`, check the browser Network panel for missing files, redirects
   and MIME types. Copy the complete export, including generated snippets.
2. For `fetch-unavailable` or `wasm-unavailable`, check browser restrictions.
   For `webgl2-unavailable`, check hardware acceleration. Use HTTPS for WebGPU.
3. An adapter probe times out after five seconds. Once the renderer requests a
   device, it has 30 seconds to acquire it. Bundle loading has a two-minute deadline. A failed second attempt leaves a visible
   error. Check the console for the original cause before reloading.
