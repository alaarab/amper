// Usage: node engine/amper_tools/run-wasi.mjs <wasm-binary> [args...]
import { readFile } from "node:fs/promises";
import { WASI } from "node:wasi";

const [binary, ...args] = process.argv.slice(2);
const wasi = new WASI({
  version: "preview1",
  args: [binary, ...args],
  preopens: { ".": process.cwd() },
});
const { instance } = await WebAssembly.instantiate(
  await readFile(binary),
  wasi.getImportObject(),
);
process.exitCode = wasi.start(instance);
