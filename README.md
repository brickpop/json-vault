# LSON DB

LSON DB is a JSON ledger database you can embed in your app. It keeps a vault’s history as Git commits in a repository the user controls. Queries run in memory over typed records.

Desktop apps can edit and save offline. Optional password encryption protects document bodies. The same Rust library runs natively and in WebAssembly.

## Use the crate

Use Rust 1.101 or newer. Add `lsondb = "0.1"` under `[dependencies]` in your `Cargo.toml`. For desktop sync or a browser vault, use `lsondb = { version = "0.1", features = ["remote"] }` instead.

Start with the [working examples](https://github.com/brickpop/lson-db/blob/main/examples.md). The library is [MPL-2.0](https://github.com/brickpop/lson-db/blob/main/LICENSE); the separate `lsond` server is [AGPL-3.0](https://github.com/brickpop/lson-db/blob/main/crates/lsond/LICENSE).

## Should I use it?

Choose LSON DB when an app owns a bounded set of JSON records, needs exact schema checks, indexed lookup, atomic edits and local history. It is designed for desktop and web apps; mobile remains untested. The database allows up to one million rows, 256 MiB of encoded JSON and 1.5 GB estimated memory; all rows are held in memory. A large open or whole-database migration may need substantially more RAM. Choose lower `Limits` for smaller devices and test representative data.

Passwords seal row bodies; collection names, row IDs, manifest metadata, Git commits and file sizes remain visible. A plain vault is readable by its Git host. Encryption does not prove a remote copy is the newest. See [protection and format details](reference.md#open-file-format).

Plain vault content and device keys rely on TLS in transit; have your proxy offer the hybrid post-quantum group X25519MLKEM768 (negotiation is best effort), and prefer encrypted vaults for long-lived data.

Store money as `Type::Decimal` strings (for example, `"12.34"`): JavaScript numbers lose integer precision above 2^53.

## Why LSON DB

- **The ledger stays with the data.** Earlier commits keep rows even after deletion. Devices use their shared history to merge offline edits.
- **Your schema is code.** Define typed fields, [unique fields](reference.md#unique-fields), indexes and references; rows are checked in memory on every edit and open. When an older vault opens, your versioned conversions run; saving records the upgrade.
- **Queries use Rust calls.** Read by ID or exact indexed match, page through a stable view and apply atomic edits against a revision. There is no SQL to compile at runtime and no risk of SQL injection.
- **Plain data stays readable.** Scripts and agents can read a plain vault with Git and a JSON parser. Make edits through the library so its row format, manifest digests and Git commit stay consistent. Encrypted rows need the password and a compatible reader.
- **Embed it where the app runs.** Use the Rust library in a server or desktop app, or use its in-memory core in browser WASM. A browser vault saves online to `lsond`.

Choose **SQLite** for larger datasets or ad-hoc SQL, and a server database such as PostgreSQL for many concurrent writers. Choose **Redis** for a shared network cache or queue.

| | LSON DB | SQLite | Redis |
| --- | --- | --- | --- |
| Schema and validation | Defined in code, checked on every edit and open | Tables and constraints; flexible types unless `STRICT` | None built in; the app checks |
| Migrations | Versioned conversions on open | App-managed SQL | App-managed |
| Queries | By ID or exact indexed match; the rest is Rust code | Full SQL: joins, ranges, sorting, totals | By key and data type; search features available |
| Query injection risk | No SQL text to inject | Use parameters; string-built SQL risks injection | Not through a normal client; avoid untrusted Lua scripts |
| Runtime query compilation | None | SQL compiled at runtime; prepared statements can be reused | Dispatches commands |
| Data format and lock-in | Plain JSON Lines in Git; use the library for edits | Documented database file | Snapshots (RDB) or an append-only log (AOF) |
| Embedding | Rust server or desktop; browser WASM with online save | Native library; official WASM build with browser storage | Network server |
| History and sync | Git commits and optional remote sync | None built in; session extension can record changes | Replication, no document history |
| Encryption | Optional password; row IDs and collection names stay visible | App layer or extension | TLS in transit; at rest left to disk or host |
| Scale | Up to 1 million rows, 256 MiB of JSON and 1.5 GB estimated memory; [browser cap: 768 MB per version](reference.md#use-a-vault-in-a-browser) | Suits larger databases | Limited by available memory |
| Concurrent writers | One at a time; `Busy` if occupied, `Stale` for an old edit revision, `Conflict` if another save moved the head | One writer at a time; others wait or get busy | Shared server orders commands |

## Choose a component

| Need | Use | Where data is saved | Start here |
| --- | --- | --- | --- |
| Temporary data, tests or a WASM working set | `Database` | Memory only | [In-memory books](examples.md#try-the-in-memory-database) |
| Offline desktop app | `Vault` on macOS, Linux or Windows | Local disk after `save` | [Desktop save and reopen](examples.md#save-a-desktop-vault). At startup, [compact the existing vault](reference.md#compact-a-local-vault) before opening it, only if no other process has it open. |
| Backup to GitHub or sync desktop devices | `Vault` with the `remote` feature and a compatible Git host or `lsond` | Local save, then a separate push | [Back up to GitHub](examples.md#back-up-to-github) or [sync two devices](examples.md#sync-two-desktop-devices) |
| Browser vault | `RemoteVault` with the `remote` feature and `lsond` | Memory until an online save succeeds | [Browser app](examples.md#browser-app) |
| Host private vaults with device keys and browser origins | `lsond` on Linux or macOS | One Git repository per vault | [Operator guide](crates/lsond/README.md) |

The [scenario guide](https://github.com/brickpop/lson-db/blob/main/examples.md) covers local save, backup, sync, conflicts, schema upgrades, encryption and recovery. The [reference](reference.md) covers limits, format, permissions, Git safety, compaction and browser setup. Public Rust API details are in `cargo doc --open`; use `cargo doc --features remote --open` for the remote API.

## Build this repository

Install stable Rust, rustfmt, Clippy, a native linker, Git 2.39 or newer with SHA-256 support on `PATH`, Node.js, Python 3 and `just`. Add WASM with `rustup target add wasm32-unknown-unknown`. On Linux and macOS, also run `rustup target add aarch64-apple-darwin` for the server check. Run `just check`, `just test` and `just build`. For the desktop remote feature, follow the [remote build prerequisites](reference.md#check-the-remote-feature) and run `just features=remote check test build`. `just test-docs` also needs a C compiler; it runs the desktop and memory Rust scenarios against local fixtures, including remote examples. Follow the [Chromium setup](reference.md#test-in-chromium) and run `just test-browser`.
