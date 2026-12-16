// Run the preview module up to validation, without a headset or GPU.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const html = fs.readFileSync(__dirname + "/vr/index.html", "utf8");
const source = html.split('<script type="module">')[1].split("</script>")[0]
  .replace('import {enterVR} from "./webxr.mjs";', "");
const AsyncFunction = (async () => {}).constructor;
(async () => {
  for (const name of ["mint", "ball", "berry"]) {
    const scene = JSON.parse(fs.readFileSync(__dirname + "/vr/main.json"));
    scene.renamed = scene[name];
    delete scene[name];
    const message = {};
    const document = {querySelector(selector) {
      assert.equal(selector, "p");
      return message;
    }};
    const fetch = async path => {
      assert.equal(path, "scenes/main.json");
      return {json: () => scene};
    };
    await new AsyncFunction("fetch", "document", source)(fetch, document);
    assert.match(message.textContent, new RegExp("scenes/main.json.*" + name));
  }
})();
