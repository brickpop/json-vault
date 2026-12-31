import init, { Client, derive, check_book, check_unique } from "./browser_check.js";
const ready = init();
const real = globalThis.fetch;
let reads = 0;
let advertisement, download;
let shallow, failRefs, completed, next, release, race, huge;
const check = (value, label) => {
  if (!value) throw Error(label);
};
async function expect(reason, operation) {
  try {
    await operation();
  } catch (error) {
    check(String(error).startsWith(reason), "expected " + reason + " got " + error);
    return;
  }
  throw Error("expected " + reason);
}
globalThis.fetch = async (url, options) => {
  if (
    options.credentials !== "omit" ||
    options.referrerPolicy !== "no-referrer" ||
    options.redirect !== "error"
  )
    throw Error("request policy");
  if (url.endsWith("/git-upload-pack")) {
    if (download) await download(new TextDecoder().decode(options.body));
    shallow = new TextDecoder().decode(options.body).includes("000ddeepen 1\n0000");
  }
  if (url.endsWith("info/refs?service=git-receive-pack")) {
    reads++;
    if (advertisement) return advertisement(() => real(url, options));
  }
  if (failRefs && url.endsWith("info/refs?service=git-receive-pack")) {
    failRefs = false;
    throw Error("lost advertisement");
  }
  if (huge) {
    huge = false;
    return new Response(new Uint8Array(1048577));
  }
  if (next && url.endsWith("/git-receive-pack")) {
    const hook = next;
    next = null;
    return hook(
      (late = false) => real(url, late ? { ...options, signal: undefined } : options),
      options.body,
    );
  }
  return real(url, options);
};
function hold(reply = (send) => send()) {
  let notify;
  const arrived = new Promise((resolve) => {
    notify = resolve;
  });
  let finish;
  completed = new Promise((resolve) => {
    finish = resolve;
  });
  next = async (send) => {
    await new Promise((resolve) => {
      release = resolve;
      notify();
    });
    try {
      return await reply(send);
    } finally {
      finish();
    }
  };
  return arrived;
}
async function run(action, f) {
  const { memory } = await ready;
  const connect = (create) => Client.connect(f.url, f.key, f.encrypted, create);
  const open = () => connect(false);
  const create = () => connect(true);
  switch (action) {
    case "unique":
      await check_unique(f.url, f.key);
      break;
    case "check":
      await check_book(f.url, f.key);
      break;
    case "ready": {
      const blocked = hold();
      race = create().then(() => "ok", String);
      await blocked;
      break;
    }
    case "race":
      release();
      return race;
    case "redirect":
      await expect("Io", () =>
        Client.connect(location.origin + "/redirect.git", f.key, false, false),
      );
      break;
    case "create": {
      await expect("NotFound", open);
      huge = true;
      await expect("Limits", open);
      await expect("Denied", () => Client.connect(f.url, "wrong", f.encrypted, false));
      next = async (send) => {
        if (f.encrypted) await (await send()).arrayBuffer();
        throw Error("lost create");
      };
      await expect("Io", create);
      if (!f.encrypted) await expect("NotFound", open);
      const v = await (f.encrypted ? open() : create());
      await expect("Exists", create);
      check(v.has_password("test only") === f.encrypted, "access mode");
      check(v.changes() === 0, "clean vault");
      v.put("browser");
      check(v.changes() === 1, "unsaved edit");
      const id = await v.save();
      check(
        v.changes() === 0 &&
          id === v.head() &&
          id.length === (f.encrypted ? 64 : 40) &&
          (await v.save()) === id,
        "head",
      );
      v.free();
      break;
    }
    case "reopen": {
      shallow = false;
      const v = await open();
      check(v.changes() === 0, "clean reopen");
      check(shallow, "expected shallow open");
      check(v.has("browser") && v.has("desktop"), "desktop change");
      await retry(v, open);
      v.free();
      break;
    }
    case "merge": {
      const a = await create(),
        b = await open();
      check((await a.fetch()) === undefined, "no changes");
      let cached;
      advertisement = async (send) => {
        const response = await send();
        cached = new Response(await response.clone().arrayBuffer());
        return response;
      };
      await a.save();
      advertisement = null;
      a.set("local");
      b.set("remote");
      b.put("remote");
      await b.save();
      await expect("Conflict", () => a.save());
      const before = await a.fetch();
      // The upload sees an old advertisement, then loses the connection.
      advertisement = () => cached;
      next = () => {
        throw Error("not sent");
      };
      await expect("Io", () => a.save());
      advertisement = null;
      check(next === null, "upload prepared");
      await expect("Stale", () => a.merge(before, "local"));
      let request;
      const waiting = new Promise((resolve) => {
        download = (body) =>
          new Promise((resume) => {
            request = body;
            release = resume;
            resolve();
          });
      });
      const fetching = a.fetch();
      await waiting;
      await expect("Busy", () => a.discard());
      await expect("Busy", () => a.save());
      await expect("Busy", () => a.merge(before));
      download = null;
      release();
      const review = await fetching;
      check(
        request.includes("shallow " + a.head() + "\n") &&
          request.split("have ").length === 2 &&
          request.includes("have " + a.head() + "\n"),
        "offer only parent",
      );
      check(
        review.changes() === 1 &&
          review.conflicts() === 1 &&
          !review.rotates() &&
          !review.retired(),
        "whole row comparison",
      );
      await expect("Unresolved", () => a.merge(review));
      check(!a.has("remote"), "partial merge");
      a.merge(review, "local");
      await expect("Stale", () => a.merge(review));
      const head = await a.save();
      const copy = await open();
      check(copy.value() === "local" && copy.has("remote") && copy.head() === head, "merged rows");
      const fast = await b.fetch();
      b.merge(fast);
      check((await b.save()) === head, "fast forward");
      b.put("one");
      await b.save();
      const old = await a.fetch();
      a.put("edit");
      await expect("Stale", () => a.merge(old));
      a.merge(await a.fetch());
      b.put("two");
      await b.save();
      a.merge(await a.fetch());
      await a.save();
      const c = await open();
      check(c.has("one") && c.has("two") && c.has("edit"), "second merge");
      break;
    }
    case "password":
      await passwords(f, create);
      break;
    case "scale": {
      const beforeKdf = performance.now();
      derive();
      const start = performance.now();
      const v = await create();
      const empty = performance.now();
      v.fill();
      const before = performance.now();
      await v.save();
      const saved = performance.now();
      // Linear memory only grows. Each sample includes all earlier phases.
      const through_save = memory.buffer.byteLength;
      v.free();
      const copy = await open();
      const opened = performance.now();
      const through_open = memory.buffer.byteLength;
      check(copy.has((99999).toString(16).padStart(32, "0")), "last row");
      {
        const writer = await open();
        writer.put("delta");
        await writer.save();
        writer.free();
      }
      const startFetch = performance.now();
      const delta = await copy.fetch();
      const fetch_ms = performance.now() - startFetch;
      check(delta.changes() === 1, "scale comparison");
      copy.free();
      return {
        fetch_ms,
        argon2_ms: start - beforeKdf,
        create_ms: empty - start,
        save_ms: saved - before,
        open_ms: opened - saved,
        wasm_bytes: { through_save, through_open, through_fetch: memory.buffer.byteLength },
      };
    }
    default:
      throw Error("unknown action");
  }
  return "ok";
}
async function retry(v, open) {
  v.put("first");
  const blocked = hold();
  const saving = v.save();
  await blocked;
  v.put("later");
  await expect("Busy", () => v.save());
  await expect("Busy", () => v.discard());
  await expect("Busy", () => v.fetch());
  release();
  await saving;
  check(v.changes() === 1 && !(await open()).has("later"), "pin");
  const canceled = hold();
  await v.cancel(canceled);
  release();
  check(v.changes() === 1, "cancelled");
  // The detached request may have won. Wait for its response before retry.
  await completed;
  const confirmed = await open();
  check(confirmed.has("later") && (await v.save()) === confirmed.head(), "settled cancellation");
  v.remove("later");
  await v.save();
  v.put("later");
  let original;
  next = async (_, body) => {
    original = body;
    throw Error("before");
  };
  await expect("Io", () => v.save());
  v.remove("later");
  check(v.changes() === 1, "inverse");
  let exact = false;
  next = (send, body) => {
    exact = body.length === original.length && body.every((byte, i) => original[i] === byte);
    return send();
  };
  await v.save();
  check(exact && v.changes() === 0 && !(await open()).has("later"), "retry");
  const lose = async (send) => {
    await (await send()).arrayBuffer();
    throw Error("after");
  };
  v.put("refused");
  next = async () => new Response(null, { status: 403 });
  await expect("Denied", () => v.save());
  v.remove("refused");
  check(v.changes() === 0, "clear refusal");
  v.put("too-large");
  next = async () => new Response(null, { status: 413 });
  await expect("Limits", () => v.save());
  v.remove("too-large");
  check(v.changes() === 0, "first attempt 413");
  await refusedRetry(v, open);
  await replay(v, open, false);
  v.put("arrived");
  next = lose;
  await expect("Io", () => v.save());
  v.put("newer");
  await v.save();
  const copy = await open();
  check(copy.has("arrived") && copy.has("newer"), "confirmed");
  let delayed;
  v.put("undo");
  next = async () => {
    throw Error("not sent");
  };
  await expect("Io", () => v.save());
  v.remove("undo");
  check(v.changes() === 1, "unconfirmed undo");
  v.discard();
  check(v.changes() === 0, "discarded undo");
  v.put("forgotten");
  next = async (send) => {
    delayed = () => send(true);
    throw Error("delayed");
  };
  await expect("Io", () => v.save());
  v.discard();
  check(v.changes() === 0, "discarded upload");
  v.put("kept");
  await v.save();
  await (await delayed()).arrayBuffer();
  const current = await open();
  check(current.has("kept") && !current.has("forgotten") && current.head() === v.head(), "late");
  v.put("already-sent");
  next = lose;
  await expect("Io", () => v.save());
  v.discard();
  v.put("local");
  await expect("Conflict", () => v.save());
  const tip = await open();
  check(tip.has("already-sent") && !tip.has("local") && v.changes() === 1, "discard");
  tip.set("submitted");
  next = lose;
  await expect("Io", () => tip.save());
  const other = await open();
  const submitted = other.head();
  check(other.value() === "submitted", "lost save arrived");
  other.set("successor");
  await other.save();
  tip.put("local2");
  await expect("Conflict", () => tip.save());
  const previousHead = tip.head();
  huge = true;
  await expect("Limits", () => tip.fetch());
  check(
    tip.head() === previousHead &&
      tip.changes() === 2 &&
      tip.has("local2") &&
      tip.value() === "submitted",
    "fetch refusal changed rows",
  );
  const review = await tip.fetch();
  check(
    tip.head() === submitted &&
      review.conflicts() === 0 &&
      review.changes() === 1 &&
      tip.changes() === 1,
    "wrong comparison base",
  );
  tip.merge(review);
  next = async () => {
    throw Error("not sent");
  };
  await expect("Io", () => tip.save());
  failRefs = true;
  await expect("Password", () => tip.rotate("x".repeat(1025)));
  check(failRefs, "invalid password contacted host while unsettled");
  failRefs = false;
  const merged = await tip.save();
  const result = await open();
  check(
    result.head() === merged && result.value() === "successor" && result.has("local2"),
    "successor and local edit",
  );
  await replay(result, open, true);
}
onmessage = async ({ data }) => {
  try {
    postMessage(await run(data.action, data.payload));
  } catch (error) {
    postMessage({ error: String(error) + " " + (error.stack || "") });
  }
};

async function replay(v, open, advance) {
  let refused = false;
  let original;
  v.put("delayed");
  next = async (send) => {
    original = () => send(true);
    throw Error("delayed");
  };
  await expect("Io", () => v.save());
  v.remove("delayed");
  for (const [code, error] of [
    [403, "Denied"],
    [413, "Limits"],
  ]) {
    next = async () => new Response(null, { status: code });
    await expect(error, () => v.save());
    check(v.changes() === 1, "replay rejection forgot undo");
  }
  next = async (send) => {
    await (await original()).arrayBuffer();
    const winner = await open();
    check(winner.has("delayed"), "original did not land");
    if (advance) {
      winner.put("on-top");
      await winner.save();
    }
    const response = await send();
    check((await response.clone().text()).includes("ng refs/heads/main "), "retry must get ng");
    refused = true;
    failRefs = !advance;
    return response;
  };
  await expect(advance ? "Conflict" : "Io", () => v.save());
  check(refused && !failRefs && v.changes() === 1, "missing undo after ng");
  if (!advance) {
    await v.save();
    check(v.changes() === 0 && !(await open()).has("delayed"), "undo after confirmation");
  }
}

function refusal() {
  const packet = (line) => (line.length + 4).toString(16).padStart(4, "0") + line;
  return new Response(packet("unpack ok\n") + packet("ng refs/heads/main policy\n") + "0000");
}

async function passwords(f, create) {
  const unlock = (p) => Client.unlock(f.url, f.key, p);
  const lose = async (send) => {
    await (await send()).arrayBuffer();
    throw Error("reply lost");
  };
  const miss = async () => {
    throw Error("not sent");
  };
  const deny = async () => new Response(null, { status: 403 });
  const a = await create();
  let old = "test only";
  const before = reads;
  for (const invalid of ["", "wrong", "x".repeat(1025)]) {
    check(!a.has_password(invalid), "invalid password");
  }
  check(a.has_password(old), "initial password");
  await expect("Password", () => a.rotate(old));
  await expect("Password", () => a.rotate(""));
  check(reads === before, "invalid password contacted host");
  for (const mode of ["refs", "ng", "lost"]) {
    const password = "retry-" + mode;
    if (mode === "refs") failRefs = true;
    else next = mode === "ng" ? refusal : lose;
    await expect("Io", () => a.rotate(password));
    check(!failRefs && !next && a.changes() === 0, "rotation without edits");
    check(a.has_password(old) && !a.has_password(password), "unconfirmed password");
    if (mode === "lost") await expect("Password", () => a.rotate(password));
    else await a.rotate(password);
    check(a.has_password(password) && !a.has_password(old), "rotated password");
    check((await unlock(password)).head() === a.head(), "confirmed password");
    await expect("Password", () => unlock(old));
    old = password;
  }
  for (const arrives of [false, true]) {
    for (const edit of [false, true]) {
      const password = old + "x";
      let original;
      next = async (send, bytes) => {
        original = bytes;
        return (arrives ? lose : miss)(send);
      };
      await expect("Io", () => a.rotate(password));
      check(a.changes() === 0, "password only");
      if (edit) a.put(password);
      let exact = arrives;
      if (!arrives)
        next = (send, bytes) => {
          exact =
            bytes.length === original.length && bytes.every((byte, i) => original[i] === byte);
          return send();
        };
      const head = await a.save();
      const current = await unlock(password);
      check(exact && current.head() === head && current.has(password) === edit, "settled key");
      await expect("Password", () => unlock(old));
      old = password;
    }
  }
  next = miss;
  await expect("Io", () => a.rotate("middle"));
  await a.rotate("A");
  await expect("Password", () => unlock("middle"));
  const b = await unlock("A");
  const other = await unlock("A");
  a.put("edit");
  next = deny;
  await expect("Denied", () => a.rotate("refused"));
  check(a.changes() === 1 && !(await unlock("A")).has("edit"), "refused key");
  await b.rotate("B");
  await expect("Password", () => a.fetch());
  const review = await a.fetch("B");
  check(review.rotates() && !review.retired(), "key review");
  check(a.has_password("A"), "fetch keeps the current password");
  a.merge(review);
  check(a.has_password("B") && !a.has_password("A"), "merged password");
  await expect("Password", () => a.rotate("B"));
  next = deny;
  await expect("Denied", () => a.rotate("C"));
  a.discard();
  check(a.has_password("A") && !a.has_password("B"), "discarded password");
  check(!a.has("edit"), "discard merge");
  await expect("Password", () => a.fetch());
  other.merge(await other.fetch("B"));
  const refused = hold(deny);
  const attempt = other.rotate("C");
  await refused;
  other.put("kept");
  release();
  await expect("Denied", () => attempt);
  await other.save();
  check(other.has_password("B"), "saved merge password");
  check((await unlock("B")).has("kept"), "refusal retains merged key");
  await expect("Password", () => unlock("C"));
  a.put("edit");
  a.merge(await a.fetch("B"));
  const blocked = hold(lose);
  const changing = a.rotate("C");
  await blocked;
  a.put("during");
  release();
  await expect("Io", () => changing);
  const c = await unlock("C");
  check(c.has("edit") && c.has("kept") && !c.has("during") && a.changes() === 3, "pin rotation");
  await a.save();
  c.merge(await c.fetch());
  await c.save();
  next = miss;
  await expect("Io", () => a.rotate("D"));
  a.discard();
  check((await a.save()) === c.head(), "discard absent key");
  next = lose;
  await expect("Io", () => a.rotate("D"));
  a.discard();
  a.put("unsaved");
  await expect("Conflict", () => a.save());
  await expect("Password", () => a.fetch());
  a.merge(await a.fetch("D"));
  await a.save();
  const d = await unlock("D");
  next = lose;
  await expect("Io", () => a.rotate("E"));
  const winner = await unlock("E");
  winner.put("on-top");
  await winner.rotate("F");
  await expect("Conflict", () => a.rotate("never"));
  await expect("Password", () => a.fetch("wrong"));
  check(a.head() !== d.head(), "confirmed ancestor despite password");
  a.merge(await a.fetch("F"));
  await a.save();
  check(a.has("on-top"), "successor");
  const rival = await unlock("F");
  next = miss;
  await expect("Io", () => a.rotate("lost"));
  rival.put("instead");
  await rival.save();
  await expect("Conflict", () => a.rotate("also-lost"));
  a.merge(await a.fetch());
  await a.save();
  check((await unlock("F")).has("instead"), "rival instead");
}
// A policy refusal of the second request does not stop the original.
async function refusedRetry(v, open) {
  let delayed;
  v.put("held");
  next = refusal;
  await expect("Io", () => v.save());
  v.remove("held");
  check(v.changes() === 0, "refused first upload");
  v.put("held");
  next = async (send) => {
    delayed = () => send(true);
    throw Error("held");
  };
  await expect("Io", () => v.save());
  v.remove("held");
  const before = reads;
  next = refusal;
  await expect("Io", () => v.save());
  check(reads === before + 2, "expected parent reread");
  check(!next && v.changes() === 1, "refused retry lost undo");
  await (await delayed()).arrayBuffer();
  const winner = await open();
  check(winner.has("held") && v.changes() === 1, "original after parent read");
  await v.save();
  check(v.changes() === 0 && !(await open()).has("held"), "late undo");
}
