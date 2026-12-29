# JSON Vault

JSON Vault is an embeddable JSON database for apps that need typed records, offline edits and a history the user controls. A desktop app can save a local Git repository without running a server. Optional password encryption protects document bodies. The same in-memory database works in Rust and WASM.

Start with the [working examples](examples.md). The library is [MPL-2.0](LICENSE); the separate `jvd` server is [AGPL-3.0](crates/jvd/LICENSE).

## Should I use it?

Choose JSON Vault when an app owns a bounded set of JSON records, needs exact schema checks, indexed lookup, atomic edits and local history. It is designed for desktop and web apps; mobile remains untested. The database allows up to one million rows, 256 MiB of encoded JSON and 1.5 GB estimated memory; all rows are held in memory. A large open or whole-database migration may need substantially more RAM. Choose lower `Limits` for smaller devices and test representative data.

Passwords seal row bodies; collection names, row IDs, manifest metadata, Git commits and file sizes remain visible. A plain vault is readable by its Git host. Encryption does not prove a remote copy is the newest. See [protection and format details](reference.md#open-file-format).

## Why JSON Vault

- **Save offline and sync later.** Git keeps history with the data, including deleted rows.
- **Your schema is code.** Rows are checked in memory on every edit and open. When an older vault opens, your versioned conversions run; saving records the upgrade.
- **Queries use Rust calls.** There is no SQL to compile at runtime and no risk of SQL injection.
- **Plain data stays readable.** Scripts and agents can read a plain vault with Git and a JSON parser. Make edits through the library so its row format, manifest digests and Git commit stay consistent. Encrypted rows need the password and a compatible reader.
- **Embed it where the app runs.** Use the Rust library in a server or desktop app, or use its in-memory core in browser WASM. A browser vault saves online to `jvd`.

Choose **SQLite** for larger datasets or ad-hoc SQL, and a server database such as PostgreSQL for many concurrent writers. Choose **Redis** for a shared network cache or queue.

| | JSON Vault | SQLite | Redis |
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
| Offline desktop app | `Vault` | Local disk after `save` | [Desktop save and reopen](examples.md#save-a-desktop-vault). At startup, [compact the existing vault](reference.md#compact-a-local-vault) before opening it, only if no other process has it open. |
| Backup to GitHub or sync desktop devices | `Vault` with `Remote` and a compatible Git host or `jvd` | Local save, then a separate push | [Backup and sync](examples.md#back-up-to-github) |
| Browser vault | `RemoteVault` with `jvd` | Memory until an online save succeeds | [Browser app](examples.md#browser-app) |
| Host private vaults with device keys and browser origins | `jvd` on Linux or macOS | One Git repository per vault | [Operator guide](crates/jvd/README.md) |

The library's local vault works on macOS, Linux and Windows. [Browser setup and recovery rules](reference.md#use-a-vault-in-a-browser) cover `RemoteVault`. The `remote` feature enables Git smart HTTPS on desktop. `jvd` runs on Linux or macOS; mobile support is untested.

## What the library gives you

- Closed collections with required or optional typed fields, indexes and references. Every declared field is present in every row; optional values use `null`.
- Owned reads by ID, exact indexed matches, stable paging, Serde types and atomic edits against a revision.
- Versioned schemas and explicit row conversions for upgrades.
- Plain JSON Lines or encrypted document bodies in a local Git history, with conditional remote push, verified download, fetch and merge.

The [scenario guide](examples.md) covers a first database, local save, backup, device sync, conflicts, schema upgrades, encryption and a save whose result is unknown. The [reference](reference.md) covers limits, format, permissions, Git safety, compaction and recovery. Public Rust API details are in `cargo doc --open`; use `cargo doc --features remote --open` for the remote API.

## Build and check

Install stable Rust, rustfmt, Clippy, a native linker, Git with SHA-256 support, Node.js, Python 3 and `just`. Add WASM with `rustup target add wasm32-unknown-unknown`. On Linux and macOS, also run `rustup target add aarch64-apple-darwin` for the server check. Run `just check`, `just test` and `just build`. For the desktop remote feature, follow the [remote build prerequisites](reference.md#check-the-remote-feature) and run `just features=remote check test build`. `just test-docs` also needs a C compiler; it runs the desktop and memory Rust scenarios against local fixtures, including remote examples. Run the browser module with `just test-browser`.
