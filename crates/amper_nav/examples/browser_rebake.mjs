// Build browser_rebake for wasm32-unknown-unknown, then pass its .wasm path.
import { readFile } from "node:fs/promises";

const moduleBytes = await readFile(process.argv[2]);
const { instance } = await WebAssembly.instantiate(moduleBytes);
if (instance.exports.main(0, 0) !== 0) throw new Error("rebake failed");
console.log("Browser rebake passed");
