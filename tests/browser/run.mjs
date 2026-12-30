import { chromium } from "playwright";
import { createServer } from "node:http";
import { execFileSync, spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { once } from "node:events";
import assert from "node:assert/strict";
import { createInterface } from "node:readline";

const web = process.argv[2];
// Cargo can select a target-specific directory even for a host build.
const artifacts = readFileSync(0, "utf8")
  .trim()
  .split("\n")
  .map((line) => JSON.parse(line))
  .filter((item) => item.reason === "compiler-artifact" && item.executable);

function binary(name) {
  const matches = artifacts.filter((item) => item.target.name === name);
  assert.equal(matches.length, 1, `expected one ${name} binary`);
  return matches[0].executable;
}

const desktop = binary("browser-check");
const lsond = binary("lsond");
const git = process.argv[3];
const root = mkdtempSync(join(tmpdir(), "browser-"));
const state = join(root, "state");
const cli = (command, ...args) =>
  execFileSync(lsond, [command, state, ...args], { encoding: "utf8" });
const host = "127.0.0.1";
async function listen(server) {
  server.listen(0, host);
  await once(server, "listening");
  return host + ":" + server.address().port;
}
let redirected = 0,
  redirectAttempts = 0;
const pageServer = createServer((req, res) => {
  const path = req.url;
  if (path === "/") {
    res.setHeader("Content-Type", "text/html");
    return res.end("<!doctype html><title>Vault test</title>");
  }
  if (path.startsWith("/redirect.git/")) {
    redirectAttempts++;
    res.writeHead(307, { Location: "/sink" });
    return res.end();
  }
  if (path === "/sink") redirected++;
  if (path === "/create.js") {
    res.setHeader("Content-Type", "text/javascript");
    return res.end(readFileSync("../../examples/browser/create.js"));
  }
  if (path === "/online.js" || path === "/offline.js") {
    res.setHeader("Content-Type", "text/javascript");
    return res.end(
      readFileSync(path === "/online.js" ? "../../examples/browser/worker.js" : "offline.js"),
    );
  }
  if (
    path === "/worker.js" ||
    /^\/(browser_check(_bg\.wasm|\.js)|snippets\/[a-z0-9_-]+\/src\/git\/fetch\.js)$/.test(path)
  ) {
    res.setHeader("Content-Type", path.endsWith(".wasm") ? "application/wasm" : "text/javascript");
    return res.end(readFileSync(path === "/worker.js" ? "worker.js" : join(web, path)));
  }
  res.writeHead(404).end();
});
let browser, server;
try {
  const origin = "http://" + (await listen(pageServer));
  cli("init");
  const fixtures = {};
  for (const name of ["plain", "secret", "race", "scale", "merge", "unique", "password", "books"]) {
    cli("add-vault", name, name === "plain" ? "sha1" : "sha256", git);
    cli("add-origin", name, origin);
    const key = cli("issue-key", name, "browser").trim().split(/\s+/).at(-1);
    fixtures[name] = {
      key,
      encrypted: name !== "plain",
    };
  }
  const issue = (name, label) => cli("issue-key", name, label).trim().split(/\s+/).at(-1);
  const raceKey = issue("race", "second");
  const devices = [issue("plain", "desktop"), issue("secret", "desktop")];
  server = spawn(lsond, ["serve", state, host + ":0", git], { stdio: ["ignore", "ignore", "pipe"] });
  const logs = createInterface({ input: server.stderr });
  logs.on("line", (line) => {
    if (/^lsond request body [a-z][a-z0-9-]*: Full$/.test(line))
      console.error("lsond refused the upload: insufficient storage (HTTP 507)");
  });
  const [first] = await Promise.race([
    once(logs, "line", { signal: AbortSignal.timeout(10000) }),
    once(server, "exit").then(() => {
      throw Error("lsond exited before startup");
    }),
  ]);
  const match = /^lsond listening on (127\.0\.0\.1:\d+)$/.exec(first);
  assert.ok(match, "expected lsond loopback address");
  for (const [name, f] of Object.entries(fixtures)) {
    f.url = "http://" + match[1] + "/" + name + ".git";
  }
  const second = { ...fixtures.race, key: raceKey };
  browser = await chromium.launch({ chromiumSandbox: true, executablePath: process.env.CHROME });
  async function worker(script = "/worker.js") {
    const page = await browser.newPage();
    await page.goto(origin);
    await page.evaluate((script) => {
      globalThis.client = new Worker(script, { type: "module" });
    }, script);
    return (action, fixture) =>
      page.evaluate(
        ([action, fixture]) =>
          new Promise((resolve, reject) => {
            const timeout = setTimeout(() => reject(Error("worker timeout")), 120000);
            client.onmessage = ({ data }) => {
              clearTimeout(timeout);
              if (data.error) reject(Error(action + " " + data.error));
              else resolve(data);
            };
            client.onerror = (e) => reject(Error(e.message));
            client.postMessage({ action, payload: fixture });
          }),
        [action, fixture],
      );
  }
  const a = await worker();
  for (const f of [fixtures.plain, fixtures.secret]) {
    await a("create", f);
    execFileSync(desktop, [f.url, String(f.encrypted)], { input: devices.shift() + "\n" });
    await a("reopen", f);
    console.log("desktop round trip", f.encrypted ? "encrypted" : "plain");
  }
  await a("redirect", fixtures.plain);
  assert.equal(redirectAttempts, 1);
  assert.equal(redirected, 0);
  const setup = await worker("/create.js");
  const { url, key } = fixtures.books;
  const credentials = { url, key, password: "test only" };
  assert.equal(await setup("create", credentials), "created");
  const books = await worker("/offline.js");
  assert.equal(await books("open", credentials), "open offline");
  assert.equal(await books("open", credentials), "ready");
  assert.equal(await books("edit", { title: "Dune" }), "edited");
  assert.equal(await books("save"), "save offline");
  assert.equal(await books("save"), "saved");
  await a("check", fixtures.books);
  await a("merge", fixtures.merge);
  await a("unique", fixtures.unique);
  await a("password", fixtures.password);
  const b = await worker();
  await Promise.all([a("ready", fixtures.race), b("ready", second)]);
  const results = await Promise.all([a("race"), b("race")]);
  assert.deepEqual(results.sort(), ["Exists", "ok"]);
  console.log("100000 encrypted rows", await b("scale", fixtures.scale));
  // One genesis and exactly one commit per confirmed edit. Neither
  // a retry nor a stale upload may add a second copy.
  for (const [name, n] of Object.entries({
    plain: 21,
    secret: 21,
    race: 1,
    scale: 3,
    merge: 6,
    password: 21,
    books: 2,
  })) {
    const args = ["-C", join(state, "repos", name + ".git")];
    execFileSync(git, [...args, "fsck", "--strict", "--no-dangling"]);
    assert.equal(
      execFileSync(git, [...args, "rev-list", "--count", "refs/heads/main"], {
        encoding: "utf8",
      }).trim(),
      String(n),
    );
  }
  console.log("browser_vault ok");
} finally {
  await browser?.close();
  if (server && server.exitCode === null && !server.signalCode) {
    const exit = once(server, "exit");
    server.kill();
    await exit;
  }
  pageServer.close();
  rmSync(root, { recursive: true });
}
