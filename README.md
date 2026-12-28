# JSON Vault

JSON Vault is designed as one embeddable JSON database for desktop, web (WASM), and mobile apps. The aim is local operation where file storage is available and remote access through `jvd`. v0.1 ships local vaults on macOS, Linux and Windows, plus an in-memory database for WASM. Remote sync, browser vault access, and mobile support are planned; mobile is untested today.

A local vault stays in a Git repository you control: plain vaults use readable JSON Lines files, Git keeps history, and ordinary Git tools make backups without a server. Optional password encryption seals document bodies; collection names, row IDs and Git history remain visible.

## What you can do

- Define collections that reject undeclared fields, with typed values, indexes and references between rows.
- Read by ID or exact match on an indexed field, page through a stable view, and use Serde types.
- Apply atomic edits and keep schema versions so a newer app can open an older local vault.

Net Worth, a private wealth tracker, can use this for linked financial records. Other uses include offline catalogs and notes.

## Components

```text
Your app (Rust)
    │
  Vault ─────── create, open, changes, save, discard
    ├─ Database ── schema versions, rows, indexes, queries, edits (also in WASM)
    ├─ Codec ───── rows ↔ manifest and JSON Lines files, plain or encrypted
    └─ Git ─────── read and write commits in a local bare Git repository
```

The codec turns rows into files and back; Git storage handles the disk. `Vault` connects the database to local storage on macOS, Linux and Windows. The WASM build provides the in-memory database only.

## How it fits into an app

A desktop app embeds the library and chooses a local path. Back up with `git clone --bare --no-hardlinks books.git backup.git`, or push the vault to a Git host yourself. The host repository must use the vault's object format, SHA-256 or SHA-1. On GitHub, choose the format when creating the repository; [SHA-256 is in public preview](https://blog.github.com/changelog/2026-12-03-sha-256-git-repositories-are-now-in-public-preview/), and the format cannot change later.

If another process saved first, `save` returns `Conflict`. Keep the original vault open and read its `changes()`, which reports net whole-row puts and deletions even after partial updates; open the latest vault separately, compare the rows, then reapply the edits you want. Close all apps using the vault before `git gc`, fetch, pull or another Git write. A pull that creates a merge commit is not safe.

## Planned sync server

`jvd` will be a sync server that speaks Git smart HTTPS and stores each user vault as a Git repository. It will issue one access key per device and vault; each browser counts as a device. It will handle Git objects and access checks without decoding user records or needing the vault password. Desktop apps will be able to sync through `jvd` or another Git host. Browser apps will read and write through `jvd` while keeping the open vault in memory. None of this is in v0.1; password changes are also unavailable.

## Keep your data safe

- Never rebase, amend or merge a vault's history. Merge commits are refused in both modes; rewriting encrypted history breaks authenticated parent links.
- Never change a released schema version. Add a new version instead. Only code inside `change_rows` may change without changing its fingerprint.
- Rename a collection or field with `rename_model` or `rename_field`. Dropping it and adding a new one loses its values at the next save.

## Open file format

Each commit on `main` contains a readable `manifest.json` and up to 256 JSON Lines parts per collection. A row is stored in `<collection>/xx.jsonl`, where `xx` is two lowercase hex digits: the first byte of the SHA-256 of its UTF-8 ID. Empty collections have no folder. The manifest lists every collection with one digest each, even empty ones. It also holds the vault's visible schema version and fingerprint. Password mode authenticates the manifest; it does not hide it.

Plain parts contain one complete JSON document per line. Encrypted parts expose each row's ID and seal the complete document, including its ID, inside `body`. Use random IDs. Encryption does not prove that a backup is the newest copy.

In a working copy of a plain vault with a nonempty `books` collection, rebuild it in ID order with jq 1.7 or later. Replace `id` with the collection's primary key name if it differs:

```sh
cat books/*.jsonl | jq -Rrs 'split("\n") | map(select(length > 0)) | sort_by(fromjson.id)[]'
```

## Where a vault can live

On macOS and Linux, `create` and `open` require a vault folder owned by the current user and set its permissions to `0700`. If that change cannot be made, opening fails. A vault on read-only media opens only if its folder is already owned by you and set to `0700`; a folder owned by another user is refused. Links and special files inside a vault are refused. On Windows, the library does not change permissions; keep the vault in your private profile folder.

## Start using it

See the [Rust examples](examples.md) for a complete create, edit, save and reopen flow and a schema upgrade. The code blocks compile in the documentation test suite. For API details, see [database](src/lib.rs), [queries](src/query.rs), [schema](src/schema.rs), [vault](src/vault.rs) and [file codec](src/codec/files.rs). Run `cargo doc --open` for the public Rust API. Install stable Rust, rustfmt, Clippy, a native linker, Git with SHA-256 support, Node.js and `just`; add the WASM target with `rustup target add wasm32-unknown-unknown`. Then run `just check`, `just test` and `just build`.
