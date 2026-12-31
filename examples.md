# LSON DB scenarios

Run all `just` and `cargo run --example` commands from the [repository root](https://github.com/brickpop/lson-db). The [desktop examples](https://github.com/brickpop/lson-db/tree/main/examples/) share [`examples/common/mod.rs`](https://github.com/brickpop/lson-db/blob/main/examples/common/mod.rs). Run `just test-docs` to compile and exercise the local cases. Remote examples also run against disposable loopback Git hosts. Live hosts are opt-in and need a dedicated empty private repository. The browser worker and Rust module run in Chromium against a disposable `lsond` host with `just test-browser`.

## Try the in-memory database

In your own app, add `lsondb = "0.1"` and `serde_json = "1"` under `[dependencies]` in `Cargo.toml`. Try this in `src/main.rs`.

```rust
use lsondb::{Database, DbSchema, Model, Type};
use serde_json::json;

fn main() -> Result<(), lsondb::Error> {
    let books = Model::closed("books")
        .primary_key("id", Type::Text)
        .required("title", Type::Text);
    let schema = DbSchema::new(1).add_model(books).build()?;
    let book = json!({"id": "b1", "title": "Dune"});
    let db = Database::memory(schema, vec![("books", book)])?;
    if let Some(row) = db.view().collection("books")?.get("b1")? {
        println!("{}", row["title"]);
    }
    Ok(())
}
```

Use [`memory.rs`](https://github.com/brickpop/lson-db/blob/main/examples/memory.rs) when the app needs typed JSON rows, indexed lookup and paging but controls persistence itself. It declares a closed `books` model, writes two rows atomically and reads them in ID order. Run `cargo run --locked --example memory`. The database disappears when the process ends.

## Save a desktop vault

Use [`desktop.rs`](https://github.com/brickpop/lson-db/blob/main/examples/desktop.rs) for an offline app. It creates a private local vault, edits a row, saves, drops the handle and reopens the exact saved row. Run `cargo run --locked --example desktop`. The example uses a temporary folder; choose a stable app-owned folder for real data and do disk work away from the UI thread.

## Back up to GitHub

Use [`github_check.rs`](https://github.com/brickpop/lson-db/blob/main/examples/github_check.rs) to push a saved local vault and download an independent copy. It requires `LSONDB_GITHUB_URL` and `LSONDB_GITHUB_TOKEN`; the URL must name an **empty, private SHA-256 repository** dedicated to this check, and the token needs Contents read/write permission. Run `just github-check`, then remove the token from your environment. It leaves the synthetic commit on GitHub. Keep the token in the system keychain in an app. A push sends saved history, not unsaved memory edits. [Remote limits and failure rules](https://github.com/brickpop/lson-db/blob/main/reference.md#back-up-to-a-git-host) apply.

## Sync two desktop devices

Use [`sync.rs`](https://github.com/brickpop/lson-db/blob/main/examples/sync.rs) for two local copies with a shared Git smart HTTPS host. It pushes from the first, downloads to the second, pushes a new row there, then fetches, merges and saves on the first. Set `LSONDB_SYNC_URL` and `LSONDB_SYNC_TOKEN` for a dedicated **empty SHA-1 repository** and run `cargo run --locked --features remote --example sync`. The example uses a fixed demonstration password; supply the user's own password securely in an app. For `lsond`, the [operator setup](https://github.com/brickpop/lson-db/blob/main/crates/lsond/README.md#install-and-start) creates a SHA-256 sample vault that cannot host this example. After `lsond init`, create a separate empty vault with `lsond add-vault STATE demo sha1`, then run `lsond issue-key STATE demo desktop`. Set `LSONDB_SYNC_URL=https://HOST/demo.git` and `LSONDB_SYNC_TOKEN` to the issued access key.

## Resolve a conflicting edit

Use [`conflict.rs`](https://github.com/brickpop/lson-db/blob/main/examples/conflict.rs) for a push conflict. Set `LSONDB_SYNC_URL` and `LSONDB_SYNC_TOKEN` for a fresh, empty private SHA-1 repository. Both copies change `b1`; the second push returns `Conflict`. The example fetches, checks the whole-row conflict, chooses the first copy's row and saves before pushing. Run `cargo run --locked --features remote --example conflict`. A local save conflict has a different [recovery path](https://github.com/brickpop/lson-db/blob/main/reference.md#how-it-fits-into-an-app). A real app must show both rows and ask the user which to keep. Never silently choose one user's edit.

## Upgrade a schema

Use [`schema_upgrade.rs`](https://github.com/brickpop/lson-db/blob/main/examples/schema_upgrade.rs) to keep version 1, rename `title` to `name` in version 2, add a required Boolean and an optional text field, then save and reopen. Run `cargo run --locked --example schema_upgrade`. Keep every released schema version and its conversion behavior in the app. An optional field is stored as a present key with `null`, so a Serde row should use `Option<T>` without `skip_serializing_if`.

## Choose plain or encrypted storage

Use [`encryption.rs`](https://github.com/brickpop/lson-db/blob/main/examples/encryption.rs) to compare plain and password vaults with the same schema and row. Run `cargo run --locked --example encryption`. Replace the demonstration password. Password mode seals row bodies, but collection names, IDs, sizes and history remain visible. A vault password decrypts those bodies; a host access key authorizes network access and cannot decrypt them. Use random IDs when these reveal sensitive facts. Old backups remain readable with their old password after a password change.

## Start a fresh vault

Use [`fresh_vault.rs`](https://github.com/brickpop/lson-db/blob/main/examples/fresh_vault.rs) when old history must be removed after a password change. **Test it first:** `cargo test --locked --features remote --example fresh_vault` uses two disposable repositories and independently downloads and compares the new rows.

**For a live vault**, stop writes on every device. Reconcile changes you want to keep from the host and other copies into the source vault before copying; a download of the new vault cannot reveal edits left behind in the old host. The command below requires the exact encrypted version 1 `books` schema in [`examples/common/mod.rs`](https://github.com/brickpop/lson-db/blob/main/examples/common/mod.rs), and its `collect()` requires all books to fit the default 64 MiB result limit. For another schema, adapt the example first: read every collection from one pinned view and apply related rows together so references validate. Repeat only the copy step for each collection, then save and push once.

Set `LSONDB_OLD_PATH`, unused `LSONDB_NEW_PATH`, `LSONDB_CURRENT_PASSWORD`, `LSONDB_FRESH_PASSWORD`, `LSONDB_NEW_URL` and `LSONDB_NEW_TOKEN`, then run `cargo run --locked --features remote --example fresh_vault`. The new URL must name an empty private SHA-1 repository. The command opens the old vault, creates a new password vault, copies its current `books` rows, pushes and stops. Independently download and compare all rows before deleting the old local vault and host repository. Remove old backups separately; this recipe does not erase them. These environment variables are for the CLI example; an app should obtain credentials through its secure UI and storage.

## When a save's result is unknown

Use [`save_unknown.rs`](https://github.com/brickpop/lson-db/blob/main/examples/save_unknown.rs) as a tested single-writer recovery flow. Run `cargo test --locked --example save_unknown`. Its four core cases cover an edit made while a save is in flight, an edit back to the original value, an added then deleted row, and a save that did not land. The tests arrange the post-error states; the last case also forces a real `Io` refusal. Two extra tests keep the original handle after a failed reopen and retry the original when its head advanced. Follow the [complete recovery steps](https://github.com/brickpop/lson-db/blob/main/reference.md#recover-a-save-with-an-unknown-result) before using the flow in an app.

## Browser app

**Run the test.** Follow the [Chromium setup](https://github.com/brickpop/lson-db/blob/main/reference.md#test-in-chromium) and run `just test-browser`. It starts a temporary `lsond`, creates an encrypted vault, tests recovery after interrupted requests and reopens the saved book. The temporary vault disappears when the test ends.

**Use your own page.** Use a dedicated demo repository. **Every successful open in the page below inserts or replaces book `b1` with “Dune” and saves it.** The vault must use the exact [version 1 books schema](https://github.com/brickpop/lson-db/blob/main/examples/browser/online.rs), with a text ID and an indexed title.

1. Follow the [operator guide](https://github.com/brickpop/lson-db/blob/main/crates/lsond/README.md#install-and-start) to add an empty repository, issue a browser access key and allow your page’s origin with `add-origin`.
2. Serve the contents of `target/web/` from the test build (`$CARGO_TARGET_DIR/web/` if set). Keep the generated JS, WASM and `snippets/` together. The module loads the [fetch adapter](https://github.com/brickpop/lson-db/blob/main/src/git/fetch.js) automatically. Copy [create.js](https://github.com/brickpop/lson-db/blob/main/examples/browser/create.js) and [the example worker.js](https://github.com/brickpop/lson-db/blob/main/examples/browser/worker.js) beside them. Serve your page there too, over HTTPS. The worker in `tests/browser/` is for testing only.
3. Supply the HTTPS repository `url`, device `key` and vault `password` at runtime. Your page provides `showStatus` to display replies. A new repository has no vault yet. Run this once to call `RemoteVault::create` with the books schema. Wait for `created`. If the reply is lost, try opening before creating again.

```js
const setup = new Worker("./create.js", { type: "module" });
setup.onmessage = ({ data }) => showStatus(data);
setup.postMessage({ action: "create", payload: { url, key, password } });
```

**Open and edit.** Send one request at a time. The worker accepts only `open`, `edit` and `save`.

```js
const worker = new Worker("./worker.js", { type: "module" });
const openBooks = () => worker.postMessage({ action: "open", payload: { url, key, password } });
const saveBooks = () => worker.postMessage({ action: "save" });
worker.onmessage = ({ data }) => {
  if (data === "ready") worker.postMessage({ action: "edit", payload: { title: "Dune" } });
  else if (data === "edited") saveBooks();
  else showStatus(data);
};
openBooks();
```

- **open offline** means there is no handle. Check connectivity, the URL and the allowed origin, then call `openBooks()` with the credentials available.
- **save offline** means the automatic retry also failed. Check connectivity and the server's `STATE` filesystem or quota: HTTP 507 for low space also appears as `Io`. Keep the same worker alive and call `saveBooks()` when the cause is resolved. Only `saved` confirms the edit. Reloading loses unsaved work.
- **conflict** means another writer advanced the vault. Extend the worker with Rust [fetch and merge](https://github.com/brickpop/lson-db/blob/main/reference.md#use-a-vault-in-a-browser) to review both versions before saving.
