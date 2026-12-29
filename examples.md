# Examples

In your app's `Cargo.toml`, add `json-vault = { path = "/absolute/path/to/json-vault" }` and `serde_json = "1"` under `[dependencies]`; replace the path with your checkout. The Rust blocks go in `src/main.rs` as separate examples. On desktop, create the private parent directory first and choose an unused vault path inside it.

## Create, edit, save and reopen

```rust,no_run
use json_vault::{DbSchema, Edit, Model, ObjectFormat, Options, Type, Vault};
use serde_json::json;
use std::{error::Error, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let path = Path::new("/path/to/private/books.git");
    let schema = DbSchema::new(1)
        .add_model(Model::closed("books")
            .primary_key("id", Type::Text)
            .required("title", Type::Text)
            .index("title"))
        .build()?;
    let vault = Vault::create(path, schema.clone(),
        Options::password("choose-a-password".into()), ObjectFormat::Sha256)?;
    let db = vault.db();
    db.apply(db.view().revision(),
        vec![Edit::put("books", json!({"id":"b1","title":"Untitled"}))])?;
    // Check an app rule against the preview before publishing the edits.
    let view = db.view();
    let edits = vec![Edit::update("books", "b1", json!({"title":"Dune"}))];
    let preview = view.with(edits.clone())?;
    if preview.collection("books")?.find().where_eq("title", "Dune").collect()?.len() > 1 {
        return Err("Duplicate title".into());
    }
    drop(preview);
    db.apply(view.revision(), edits)?;
    let books = db.view().collection("books")?.find().where_eq("title", "Dune").collect()?;
    assert_eq!(books.len(), 1);
    vault.save()?;
    drop(vault);

    let reopened = Vault::open(path, schema,
        Options::password("choose-a-password".into()))?;
    assert!(reopened.db().view().collection("books")?.get("b1")?.is_some());
    Ok(())
}
```

Replace the sample password before storing real data. The path must not already exist.

## Add a schema version

After running the first example, this second program opens its vault with version 2. It renames `title` to `name`, gives `read` the value `false`, adds an optional category as `null`, and records the upgrade when saved. Keep the complete version 1 declaration in your app too. In a typed row, use `Option<T>` for an optional field. Do not use `skip_serializing_if` for it: the stored row still requires the key when its value is `null`.

```rust,no_run
use json_vault::{DbSchema, Model, Options, Type, Vault};
use std::{error::Error, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let v1 = DbSchema::new(1)
        .add_model(Model::closed("books")
            .primary_key("id", Type::Text)
            .required("title", Type::Text)
            .index("title"))
        .build()?;
    let v2 = DbSchema::from(&v1).version(2)
        .rename_field("books", "title", "name")
        .change_model("books", |m| m.required("read", Type::Boolean)
            .optional("category", Type::Text))
        .build()?;
    let path = Path::new("/path/to/private/books.git");
    let vault = Vault::open(path, v2, Options::password("choose-a-password".into()))?;
    let book = vault.db().view().collection("books")?.get("b1")?.unwrap();
    assert_eq!(book["name"], "Dune");
    assert_eq!(book["read"], false);
    assert_eq!(book.get("category"), Some(&serde_json::Value::Null));
    vault.save()?;
    Ok(())
}
```

## Browser app

**Run the test.** Follow the [Chromium setup](README.md#test-in-chromium) and run `just test-browser`. It starts a temporary `jvd`, creates an encrypted vault, tests recovery after interrupted requests and reopens the saved book. The temporary vault disappears when the test ends.

**Use your own page.** Use a dedicated demo repository. **Every successful open in the page below inserts or replaces book `b1` with “Dune” and saves it.** The vault must use the exact [version 1 books schema](examples/browser/online.rs), with a text ID and an indexed title.

1. Follow the [operator guide](crates/jvd/README.md#install-and-start) to add an empty repository, issue a browser device key and allow your page’s origin with `add-origin`.
2. Serve the contents of `target/web/` from the test build (`$CARGO_TARGET_DIR/web/` if set). Keep the generated JS, WASM and `snippets/` together. The module loads the [fetch adapter](src/git/fetch.js) automatically. Copy [create.js](examples/browser/create.js) and [the example worker.js](examples/browser/worker.js) beside them. Serve your page there too, over HTTPS. The worker in `tests/browser/` is for testing only.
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
- **save offline** means the automatic retry also failed. Keep the same worker alive and call `saveBooks()` when connected. Only `saved` confirms the edit. Reloading loses unsaved work.
- **conflict** means another writer advanced the vault. Extend the worker with Rust [fetch and merge](README.md#use-a-vault-in-a-browser) to review both versions before saving.
