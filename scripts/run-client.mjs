// The bare Rust test harness has no stdout on wasm32-unknown-unknown.
// Require a callback after the last assertion of each mandatory journey.
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, renameSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const dir = mkdtempSync(join(tmpdir(), "json-vault-"));
try {
  const pending = new Set(["client::tests::round_trip", "client::tests::golden"]);
  globalThis.vault_test_passed = (name) => {
    if (!pending.delete(name)) throw Error("Unexpected test identity. Expected " + [...pending].join(", "));
    console.log("test " + name + " ... ok");
  };
  execFileSync("wasm-bindgen", [
    "--target", "web", "--out-dir", dir, "--out-name", "client", process.argv[2],
  ]);
  const path = join(dir, "client.mjs");
  renameSync(join(dir, "client.js"), path);
  const { initSync } = await import(pathToFileURL(path));
  const module = readFileSync(join(dir, "client_bg.wasm"));
  // wasm-bindgen 0.2.130 runs Rust main from __wbindgen_start during init.
  initSync({ module });
  if (pending.size) throw Error("Missing or failed " + [...pending].join(", "));
} finally {
  rmSync(dir, { recursive: true, force: true });
}
