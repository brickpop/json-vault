import { readFile } from "node:fs/promises";

const args = process.argv.slice(2);
const expected = args[0] === "--session" ? args.splice(0, 2)[1].split(",") : [];
const { instance } = await WebAssembly.instantiate(await readFile(args[0]));
const wasm = instance.exports;
process.exitCode = wasm.main(0, 0);
if (process.exitCode === 0 && expected.length) {
  const packed = wasm.session_results();
  const names = Buffer.from(wasm.memory.buffer, Number(packed & 0xffffffffn), Number(packed >> 32n))
    .toString("utf8").split("\n");
  if (names.pop() !== "" || names.sort().join(",") !== expected.sort().join(",")) {
    throw Error("Missing or unexpected completions. Expected " + expected.join(", "));
  }
  for (const name of names) console.log("test " + name + " ... ok");
}
