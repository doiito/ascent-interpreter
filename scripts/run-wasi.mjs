// Run the WASI Preview 1 CLI with access to one input directory.
import { readFile } from "node:fs/promises";
import { dirname, basename, resolve } from "node:path";
import { WASI } from "node:wasi";

const [modulePath, ...args] = process.argv.slice(2);
if (!modulePath || args.length === 0 || args.at(-1).startsWith("-")) {
    console.error("Usage: node run-wasi.mjs MODULE.wasm [options] FILE");
    process.exit(2);
}
const file = resolve(args.pop());
const wasi = new WASI({
    version: "preview1",
    args: ["ascent-interpreter", ...args, "--", "/input/" + basename(file)],
    env: {},
    preopens: { "/input": dirname(file) },
    returnOnExit: true,
});
const { instance } = await WebAssembly.instantiate(await readFile(modulePath), wasi.getImportObject());
process.exitCode = wasi.start(instance);
