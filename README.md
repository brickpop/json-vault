# JSON Vault

JSON Vault is an in-memory JSON database with indexed reads and atomic edits. In v0.1, macOS, Linux and Windows apps can save local vaults in bare Git repositories; WASM offers the in-memory database only. Remote Git storage, the sync server, browser reading and writing, and password changes are not available in v0.1.

## Quick start

Create a Rust app beside this checkout. Add `json-vault = { path = "../json-vault" }` and `serde_json = "1"` under its `Cargo.toml` `[dependencies]`. Put this code in the app's `src/main.rs`, then run `cargo run -- /path/to/private/books.git` from the app. Give it a new path in a private directory and replace the sample password before storing real data. Success exits silently; to run it again, choose another new path.

```rust
use json_vault::{DbSchema, Edit, Model, ObjectFormat, Options, Type, Vault};
use serde_json::json;
use std::{error::Error, path::Path};

pub fn run(path: &Path) -> Result<(), Box<dyn Error>> {
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("books")
                .primary_key("id", Type::Text)
                .required("title", Type::Text)
                .index("title"),
        )
        .build()?;

    let vault = Vault::create(
        path,
        schema.clone(),
        Options::password("choose-a-password".into()),
        ObjectFormat::Sha256,
    )?;
    let db = vault.db();
    db.apply(
        db.view().revision(),
        vec![Edit::put("books", json!({"id": "b1", "title": "Dune"}))],
    )?;
    let book = db
        .collection("books")?
        .find()
        .where_eq("title", "Dune")
        .collect()?;
    assert_eq!(book.len(), 1);
    vault.save()?;
    drop(vault);

    let reopened = Vault::open(path, schema, Options::password("choose-a-password".into()))?;
    assert!(reopened.db().collection("books")?.get("b1")?.is_some());
    Ok(())
}

pub fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args().nth(1).expect("pass a new vault path");
    run(Path::new(&path))
}
```

The same example can be run in this checkout with `cargo run --example quickstart -- /path/to/private/books.git`. Use `Options::plain()` instead of `Options::password(...)` for a plain vault. The disk API is native only; `Database::memory` provides the in-memory API on native targets and WASM.

## Schema

Declare each collection with `Model::closed`, a primary key and its fields. Closed objects reject undeclared fields at every depth. Types include text, boolean, integer, decimal, date, arrays, objects and references. Index a text, date, decimal or reference field to use `where_eq` on it. Collection names use 1–64 lowercase ASCII letters, digits, `_` or `-`; Windows reserved names such as `con` and `com1` are rejected on every platform.

Build each new version from its predecessor. `version` declares changes; `change_model` adds or changes fields. Renames happen before other changes, so use the new names afterward. For example:

```rust
use json_vault::{DbSchema, Error, Model, Type};

pub fn upgraded_schema() -> Result<DbSchema, Error> {
    let v1 = DbSchema::new(1)
        .add_model(
            Model::closed("books")
                .primary_key("id", Type::Text)
                .required("title", Type::Text),
        )
        .build()?;
    DbSchema::from(&v1)
        .version(2)
        .rename_field("books", "title", "name")
        .change_model("books", |m| m.required("read", Type::Boolean))
        .build()
}
```

Use `DbSchema::from(&v1).restate(2)` to list every model and field again. Omitted entries are removed; forgetting a rename loses those values on the next save. A type or reference change, or a new date or reference field, needs `change_rows` in that version. Its callback sees old values: keep the row ID, change only that row, and return an error for unknown values. Test upgrades from every released version. Keep released declarations unchanged, including names and versions. Only the code inside `change_rows` may change; fix other mistakes in a new version. Opening checks and converts in memory, and the next save records the upgrade.

## Read

`db.collection("books")?.get("b1")?` returns an optional owned row. `find()` without a filter lists the collection. `find().where_eq("title", "Dune").collect()?` returns every match in ID order, or `Error::LimitExceeded` with no partial result. Equality uses exact stored text, including decimal spelling.

For larger reads, `find().after("b1").iter()?.skip(10).take(100)` visits a page without a result limit. `after` starts strictly after the given ID. A cursor sees the snapshot from when the query was made, not later edits. To page through one stable state, get a `db.view()` once and start each page from that view. With a Serde type `Book`, use `db.collection("books")?.get_as::<Book>("b1")?` or `db.collection("books")?.find().collect_as::<Book>()?`. Use `Edit::put_as("books", &book)?` to serialize an application value.

## Edit and save

`db.apply(db.view().revision(), vec![Edit::put("books", document)])?` publishes one atomic in-memory batch. A put replaces the whole row. `Edit::delete` removes a row. A live query with one indexed equality filter can call `update_many` to change its matches atomically; it refuses an `after` bound. A callback error aborts the whole edit.

`vault.changes()` lists net edits since open or save. `vault.discard()?` restores the saved base. Edits are lost if the vault closes before `vault.save()?`. Saving with no changes returns the existing commit ID. A save snapshots edits at its start, so later edits remain pending.

On `VaultError::Conflict`, keep the original vault open and read its `changes()`. Open the latest vault separately, compare those edits with its rows, then reapply the edits you still want using `Edit::from(change)` and `apply` with the latest revision. Recheck references and whole-row puts before saving. On an I/O error during save, reopen and inspect the head: the save may already be visible.

| Error | Meaning or next step |
| --- | --- |
| `Error::Stale` | Refresh the revision and review the edit. |
| `Error::Busy` | Retry after the in-memory writer finishes. |
| `Error::LimitExceeded` | Narrow a write or selection; use `iter` for large reads. |
| `Error::UnsupportedQuery`, `ReadOnly` | Use a supported indexed query or edit the live database rather than a view. |
| `Error::InvalidBound` | Supply a nonempty ID or valid reference value. |
| `Error::Reference`, `Document`, `Duplicate` | Fix a missing target, invalid row or duplicate key. |
| `Error::Collection`, `Missing` | Check the collection name or row ID. |
| `Error::Schema`, `InvalidLimits` | Fix the schema declaration or limits policy. |
| `Error::Callback` | The application's update callback rejected its batch. |
| `VaultError::Busy` | Retry after the current save or edit finishes. |
| `VaultError::Conflict` | Keep the original vault open. Follow the conflict steps above. |
| `VaultError::Exists`, `NotFound` | Create at a new path, or check the path being opened. |
| `VaultError::Password`, `AccessMismatch`, `Damaged` | Check the credential, access mode or files; do not overwrite the vault. |
| `VaultError::NewerVault`, `OlderVault`, `Schema` | Use the matching application and complete schema version chain; an older vault may need opening and saving with an earlier release first. |
| `VaultError::Limits`, `Unsupported` | Check the configured limits, repository format and path. |
| `VaultError::Io` | Check the disk; after save, reopen to determine whether it completed. |

## Files, Git and backups

A vault is a bare Git repository. Each commit on `main` contains a `manifest` and one `<collection>.jsonl` file per collection, with one row per line. Each save writes a whole file for every changed collection. History can grow quickly; with all apps closed, `git gc` compacts it. SHA-256 is the default object format.

Encryption hides row contents, but collection names, row IDs, sizes, changed rows, schema version, author, dates and history remain visible. Use random row IDs. Encrypted vault authentication detects content changes, but cannot distinguish a valid older backup from the latest version. In a plain vault, file digests detect accidental damage only.

Create under a private parent directory. On Linux and macOS, the library tries to narrow file permissions but continues if that fails. On Windows, use a private profile directory; the library does not change Windows permissions. Keep the vault and its contents free of symbolic links. Back up with an independent `git clone --bare --no-hardlinks`. Pushes are safe. Close every app using the vault before `git gc`, fetch, pull or another Git write, and before copying its directory. Do not rebase, amend or merge encrypted history; those operations break authenticated parent links.

## Limits and checks

Defaults are 100,000 rows, 10,000 collected or updated matches, and 8 MiB of selected JSON bytes. Set `Options::limits` or use `Database::memory_with_limits` with `Limits::default().max_rows(...).max_matches(...).max_selection_bytes(...)`. Valid maxima are 1 million rows, 1 million matches and 64 MiB per selection. Each row allows 1 MiB of compact JSON; the database cap is 256 MiB, including unsaved edits. `iter` has no result limit, so process its rows in bounded pages.

Install stable Rust, rustfmt, Clippy, a native linker, Git with SHA-256 support, Node.js and `just`. Add WASM with `rustup target add wasm32-unknown-unknown`. From this checkout run `just check`, `just test` and `just build`. These check formatting and lint, run native and Node WASM tests, and build release libraries for both targets.
