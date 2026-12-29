import { readFile } from "node:fs/promises";

const module = await WebAssembly.compile(await readFile(process.argv[2]));
// These are pure Rust tests. Reject calls to browser bindings here. The
// browser suite runs the actual wasm-bindgen module with its generated JS.
const imports = {};
for (const { module: name, name: key } of WebAssembly.Module.imports(module)) {
    if (name.startsWith("__wbindgen_")) {
        (imports[name] ??= {})[key] = () => { throw Error(key); };
    }
}
const instance = await WebAssembly.instantiate(module, imports);
process.exitCode = instance.exports.main(0, 0);
