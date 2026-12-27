# JSON Vault

JSON Vault loads an in-memory database for Rust on native targets and
WebAssembly. Build a closed schema, load all collections together with
`Database::memory`, then use `collection` and `get` on the database or
a view. Use `find().where_eq(field, value).collect()` for an indexed text
or reference lookup. Results are owned copies. Use `apply` to publish an atomic
batch against a view’s revision. Use `update_many` on a live query to edit its
matches together. Both paths check the revision and publish once.

For explicit saves while editing, use a [memory session](#save-in-memory).
Its saved copy lasts only for the life of the session.

## Run the in-memory SDK

Install stable Rust with Cargo, rustfmt, Clippy, a native linker, Node.js
with Web Crypto and just. For the WASM tests install the CLI matching Cargo.lock.

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
```

From the repository root use `just` to list tasks, `just check` to check formatting
and lint both targets, and `just build` for both release libraries.
`just test-native` and `just test-wasm` run the same Rust tests on the host
and in Node. The native recipe also runs the documentation examples and
compile-time checks. `just test` runs both. The bare WASM harness reports failure
through its exit status. The session runner also checks and prints the
required test names on both targets.

On Linux, `just check`, `just test-native` and `just build` also lint, test
and build `local-git` alone and together with `client-codec`.
The Linux tests require GNU `timeout` from coreutils, POSIX ACL support,
directory sync, advisory locks and a writable private scratch
directory under the system temporary directory. They fail on unsupported hosts.
Default builds on both targets use only the in-memory SDK dependencies.
The root `local-git` feature exposes the same client API on Linux, macOS
and Windows. Other targets, including WASM, omit the Git engine and the
root storage API.

Run `just test-desktop` with Python 3 (`python` on Windows, `python3`
elsewhere). Keep the private local scratch directory stable through cleanup.
The standalone Rust
caller saves both profiles, exits and reopens them in fresh processes.
Failed runs can leave a private `desktop-` directory under the temporary root.
A separate reader checks ordered bytes without the client or codec.
`just test` includes this gate. With the relevant Rust targets installed,
use `just check-desktop aarch64-apple-darwin` and
`just check-desktop x86_64-pc-windows-msvc` to check compilation.
Native macOS and Windows operation remains unverified. In particular,
a host that refuses directory sync cannot confirm a save.

The workspace uses the root package by default. Linux tests also compile
the shared Git engine with test probes. Ordinary builds omit the probes.

### Read snapshots without unlocking

For synthetic desktop data, add only `json-vault-local-git`
as a path dependency from `crates/local-git`. It re-exports the shared
storage contract. Neither the adapter nor its private Git engine needs a
database schema, codec or password. Non-desktop targets return
`ReadError::UnsupportedStorage` at qualification.

Configure one private parent and one repository basename with
`LocalGit::qualify(parent, name, profile)`. Choose `Profile::Plain1` or
`Profile::Encrypted2` from trusted configuration. Qualification and reads are
blocking and read-only. They never acquire or provision a writer lock. Keep the destination and vault ID together.
Get the ID from a confirmed plaintext `Head::vault_id()` or encrypted
`EncryptedHead::vault_id()`. Provision the mapping separately for copies.

Use the same caller for both profiles. This example assumes the destination
stays reserved through delivery.

```rust
use json_vault_local_git::{ReadError, Selection, Snapshot, Storage};

fn pull(store: &impl Storage, vault: [u8; 16], last: Option<&[u8]>)
    -> Result<Option<Snapshot>, ReadError>
{
    let selected = store.observe(vault)?;
    if last == Some(selected.revision_id()) {
        return Ok(None);
    }
    selected.fetch().map(Some)
}
```

Observation checks the public profile and vault in one commit. A missing
tree can still prevent download. Fetch checks the same repository directory
and pins current again. A changed ref at this point returns `Conflict`.
A later advance can still deliver the selected bytes. Fetch verifies the
complete Git graph for that commit without following history, then checks
directory identity again. Drop unused selections promptly to release handles.

Treat the manifest and ordered collection bytes as sensitive, untrusted
input. Even an encrypted label can cover plaintext. A revision marker
compares bytes within one installation. It proves neither freshness nor
authority to edit or recover. `Snapshot::from_parts` checks sizes only.
Authenticated inspection selects current independently and cannot certify
an earlier download by name.

Before a restore or handoff, block new work, drain readers, invalidate
outstanding selections and markers, and close handles before moving files.
If releasing the reservation between calls, bind each selection to the
destination and its active generation. Recheck both under the reservation
before fetch and hold it through delivery. Require a new generation and
observation even after restoring identical bytes. Directory checks cannot
detect an in-place restore or a swap reversed between checks. If continuity
is uncertain, block reuse and retain pending publication evidence.

Run `just test-locked` for the adapter checks and both external caller cases.
Linux `just test` includes them.

### Experimental client codec

Use synthetic data only. The `client-codec` feature enables encrypted
format 2 and the shared storage client on Linux. The existing encrypted
Git trial also requires the root `local-git` feature.
Plaintext and encrypted readers are separate. Net Worth format 1 remains
in its own repository.

`just test-client-native` and `just test-client-wasm` run the codec checks
as part of the corresponding default test suites. Each requires both
`client::tests::round_trip` and `client::tests::golden`. The Node runner
checks a completion marker derived from each compiled test path. An
unrecognized Rust type name fails the check. Fixed randomness is test-only.

The caller supplies trusted vault, schema and parent evidence and approves
every public row ID on each export. IDs, sizes, order, schema fingerprint
and change patterns remain visible. Use opaque IDs. Without independent
evidence a caller can accept an older valid snapshot. A local no-op says
nothing about destination freshness.

Encrypted snapshots allow at most 100,000 rows even if the caller raises
`max_rows` to 200,000. Lines include framing and a newline. Expansion can exceed the
1 MiB line or 64 MiB total limit even when plaintext fits. These limits
and the 64 MiB password derivation cost do not bound peak memory.
The codec clears owned secret buffers on drop. Documents, views and
runtime copies may remain in memory.

### Try a conditional save in one process

Run `just test-receiver` for the shared Rust and Node WASM protocol vectors.
On Linux it also runs the [same caller](crates/receiver/tests/caller.rs)
against Git and an opaque memory store. `just test` includes these checks.
The Linux fixture enables the `experimental` feature of
`json-vault-receiver`. Local editing has no receiver dependency.

Use synthetic data only. Give one receiver exclusive ownership of an
existing, independently verified encrypted format 2 vault. The fixture
checks one fixed device grant and its service, installation and vault IDs.
It has no network listener, grant rotation or durable record of attempts.
Keep continuous ownership and exclude rollback. Only then can an unchanged
predecessor prove that an interrupted switch never took effect. Never restart
the receiver against a used installation or run two owners.

1. Call `read(&grant, &binding)`. Verify the head and authenticate the
   complete package on the client before using it. Keep the revision as
   opaque bytes. Use the separate `successor` value as the next parent.
2. Skip a clean save. For a change, freeze the expected revision, a fresh
   attempt ID, the new manifest, ordered row changes and the complete
   package fingerprint. Keep `save.evidence()?` before calling
   `save(&grant, &save)`. Later local edits stay separate.
3. After a lost reply, call `resolve(&grant, &evidence)` on the same
   receiver. Resolution never publishes. It can close an unseen attempt,
   so even a delayed copy cannot run. A recorded `Accepted` or `Refused`
   belongs to that exact request. An accepted head may have since advanced.
   Verify the result against the frozen submission before marking it saved.

An error such as `Busy` or `Unknown` gives no terminal receipt. Keep the
evidence and edits. Different evidence under the same ID gives `Mismatch`.
The fixture keeps up to 1,024 attempts without eviction. At capacity it
still resolves retained attempts but cannot close a new one.

The receiver checks public framing, ordering, sizes and file hashes.
It can see row IDs and ciphertext lengths. It has no vault password or
decryption key and cannot verify secret tags or document validity.
Keep the last verified client state if authentication fails.

### Save through either store on Linux

Run `just test-store-consumer` on Linux. The [standalone
application](tests/store-consumer/Cargo.toml) uses ordinary dependencies.
Enable `client-codec` on `json-vault` for `json_vault::store`. Choose one
destination at setup and pass it to the [same caller](tests/store-consumer/tests/journey.rs).

- For Git, enable `store` on `json-vault-local-git` and call
  `GitStore::qualify(parent, "library.git")` with a private parent directory.
- For memory, call `json_vault_snapshot::SnapshotStore::new()`. It keeps
  one current snapshot and loses everything on process exit.

Keep one store registration for the trial. A new constructor gives a fresh
scope. Retire the registration before replacing a destination. An adapter
must keep its registration and scope stable throughout each guarded call,
exclude other writers and stop all publication before returning. The client
rechecks both identifiers after approval and under exclusion. If either
changes after possible dispatch, preserve the attempt and resolve it on
the original registration without publishing again. The client checks
the encrypted bytes. It cannot detect an adapter lying about its installation.

1. Create a `Client` with the unlock password. Call `trusted_absence` for a
   fresh destination or `open` with the accepted head, trusted schema and
   limits. A fresh client can authenticate that head on the same store.
2. Pin the view to save. Pass that view and its revision to `prepare` and
   approve disclosure of every ID. A different revision gives `Stale`.
   An older pin from this database can intentionally publish older data.
   `NoChange` covers only that pin. Preserve newer edits separately.
3. For `Change`, retain the receipt with the same base and view using
   `retain_attempt`. Call `mark_dispatch_possible` before consuming the
   plan with `publish`. Keep the retained attempt even if the reply is lost.
4. After publication returns, call `resolve_and_verify`. The result describes
   the observation. Constructing a `Confirmed` label cannot authorize a save.
   Only the client can mark the retained attempt as confirmed, which allows
   `promote_submitted_once`. `Unchanged` leaves the previous base
   accepted. For `Unresolved`, keep the attempt and edits, block another
   save and retry observation only. The trial keeps pending evidence in
   memory. It provides no restart recovery for this interface.

Linux `just test` runs the caller and `just test-store`. The latter also
checks private interruption, substitution and contention cases.

### Keep editing while a store save settles

Registered Session requires Linux and the `client-codec` feature.

The [Session caller](tests/store-consumer/tests/session.rs) runs against
both stores as `session_git` and `session_snapshot`. Start with an accepted
head and a ready client. Keep one owner for this registration.

Open with `Session::open_store(&store, &mut client, &head, schema, limits)`.
The session borrows the client exclusively. Apply edits, then call
`session.prepare_store_save(session.view().revision(), approve)`.
For `Some(id)`, pin `session.target(id.clone())` before calling
`session.publish_once(id.clone())`. Check `session.status().save`
independently of the reply.

Preparation asks for approval to disclose every submitted ID, including
unchanged IDs. A clean view returns `None`. Denial preserves the draft and
previous terminal lookup. The target identifies the proposed save.
`confirmed_head()` identifies the last locally installed save. Another
writer may already have advanced the store.

Use the [save phases](#save-in-memory) even when an inverse edit makes
the draft look clean. Only a prepared save can be cancelled. A registration
mismatch before arming leaves it prepared. Once pending, retry only
`resolve` with that ID, even after a successful publication reply.
A proven refusal leaves the draft intact and repeats the original store
error through `resolve`. A different current head can leave a dispatched
save unresolved indefinitely.

Confirmation installs the authenticated snapshot and replays later edits
against it. In `Finishing`, resolution retries local work without reading
or publishing again. Keep the session alive until completion. Dropping it
loses the draft and evidence. Dropping a pending save or a confirmation
awaiting promotion also leaves the original client blocked. A new client
cannot recover the attempt. Draft protection remains `MemoryOnly` even
when the destination is Git. This trial has no restart recovery.

Git and the memory store use different parent identifiers. Changing stores in
either direction requires an explicit verified import. Authenticate the
source, approve ID disclosure and reseal the rows under a fresh vault ID
at an empty destination. Reopen and compare the result, then recheck the
source and outstanding edits before adoption. Keep the original and any
drafts. The trial provides no transfer command. Existing Git repositories
need no migration.

### Plaintext desktop storage trial

Use disposable **synthetic plaintext only**. History and abandoned objects
can retain deleted records indefinitely. Disk use can grow without bound.
There is no encryption, rollback protection or production durability guarantee.

On Linux with a SHA-256 capable Git on
`PATH`, run `just smoke`. A supervisor creates a private directory,
then separate processes create a repository, save an edit and reopen it.
The test checks the generated files with Git. The adapter never runs Git.
`just test` includes the same journey, interruption tests and fault checks.
Child tests listed as ignored run explicitly under their supervisors.

Enable `local-git` to use `json_vault::local_git`. Run these blocking calls
off the UI thread. Give `LocalGit::qualify` an absolute path to a stable,
trusted private directory. Qualification opens the parent without writing.
Use owner-only directories (0700) and files (0600) on Unix. Linux accepts
masked ACL entries that grant no effective outside access. On Windows,
supply a private parent. New entries use a protected process-user ACL.
Writers lock the parent on Unix. On Windows they exclusively create or
reuse a permanent sibling `.vault-lock` on first write. Never remove it.

The saved snapshot uses `refs/heads/vault`. Saving needs no edit journal.
Unsaved edits remain in memory. A competing writer can return `Busy`,
and publishing from a stale head fails with `Conflict`. Reopen to inspect
the winner. If an outcome is unknown, keep the same receipt and retry
only resolution. A readable snapshot alone cannot confirm a failed sync.

Only cooperating, forward-only writers may change this
namespace. Never move or replace paths, run Git maintenance or use remote
storage. Only the trial's bare SHA-256 layout is supported. A failed operation
can leave private `.vault-stage-` siblings or files under `jv-tmp`.

Prepare one plan using the appropriate path.

- **New repository.** Create a database in memory and call
   `git.prepare_plain_create("library.git", &db.view())`. Use a UTF-8
   basename of 1–128 bytes. The name `.vault-lock` and prefix `.vault-stage-` are reserved
   regardless of ASCII case. Avoid Windows device names, trailing dots or
   spaces, colons and backslashes for cross-platform use.
- **Existing repository.** Call `git.open_plain("library.git", schema, limits)`. This
   verifies the current snapshot without reading history and returns a clean
   database and opaque head. Compare that head with independent evidence
   before trusting the data. A complete replacement or rollback can pass
   internal checks.
   To save, pin `let view = db.view();` and call
   `git.prepare_plain_save(&head, &view)`. This replaces the whole snapshot.
   You must pair the intended view and destination. Any database with the
   same schema can supply the view. Its limits must admit both snapshots.
   Verification can return `LimitExceeded` before detecting a stale head.

Publish either plan in this order.

1. Retain `plan.receipt().to_bytes()` outside the repository
   before dispatch. Keep the original qualified parent in the supervisor.
   Index receipts by destination and attempt. Never overwrite an outstanding
   receipt. Dispatch only after the supervisor acknowledges retention.
2. Call `plan.publish()` once. On success pair the new head with the
   submitted view's revision. Later edits may still be unsaved even when
   `dirty_keys()` is empty, because it compares against the original load.
   Keep the draft on rejection. A conflict requires inspection.

For `Unknown` or a lost reply, stop automatic saves. Recover the trusted
receipt with `Receipt::from_bytes` and call
`git.resolve_plain("library.git", schema, limits, &receipt, publisher)`
on the original parent. Use `Publisher::Stopped` only after the consuming
call returned or the sole worker was positively reaped, with no pending,
forked or delegated copy able to publish. Otherwise use `Publisher::Unknown`.
Timeouts and lock acquisition cannot prove termination.

- `Confirmed(head)` covers only that submitted revision. After process loss,
  reopen and compare the head. Receipts cannot recover unsaved edits.
- `Unchanged` allows explicit preparation against the same base.
- For `Unresolved`, any error including `Busy`, lost parent continuity or
  missing evidence, keep the receipt and later edits for inspection. A later
  head may follow a successful attempt. Never retry blindly.

### Encrypted desktop storage trial

Enable both `local-git` and `client-codec` on the same private desktop
storage. On Linux run `just smoke-encrypted` for the supervised process journey in
[tests/encrypted_git.rs](tests/encrypted_git.rs). The default Linux tests
include that journey, publication faults and recovery. Use **disposable
synthetic data only**. Never put passwords in arguments, environment,
logs or worker messages. Each worker obtains its own password.

A surviving supervisor retains the original qualified parent, trusted
basename, vault ID, schema and confirmed receipt or accepted head outside
Git. Editing requires an exact reopen. There is no migration from plaintext.

1. For a new destination call
   `git.prepare_encrypted_create(name, &db.view(), password, approve)`.
   Register `plan.vault_id()` independently. Approve only opaque public IDs
   by collection and ID, including unchanged rows on every changed export.
2. Before dispatch, check `plan.receipt().check_origin(name, vault, &schema, prior)`.
   Use `None` only for creation against trusted absence. For the first save
   after adoption without a receipt, pass `Some(&accepted_head)` as `prior`.
   When a confirmed receipt exists, use `Some(&confirmed.target())`.
   Retain that baseline separately until the new save is confirmed.
   Reserve one worker per destination. Bind its exact receipt bytes to a
   fresh operation ID and a private channel. Echo the tuple both ways,
   then record possible authorization **before** sending a distinct final
   authorization. A failed send can still deliver it. Origin checks alone
   cannot prove dispatch.
3. Consume `plan.publish()` once. Promote only the matching target.
   For a rejected save retain the draft. For an unknown outcome or lost
   reply block further saves. Resolve only the verified pending receipt
   with `git.resolve_encrypted(name, vault, password, schema, limits, &receipt, publisher)`.
   The same termination and continuity rules as plaintext apply. Retire a
   proven never-authorized attempt only after reaping its worker.
   Never promote provisional bytes. Keep uncertain evidence for inspection.
4. Reopen with `git.open_encrypted(name, vault, &confirmed.target(), password, schema, limits)`.
   The returned database and base belong together. After editing call
   `base.prepare_save(revision, approve)`. A changed plan borrows the base.
   `None` means the current snapshot was verified under lock and matched
   at that instant. No ancestor walk or fresh password is needed to save.
   Reopen after confirmation and explicitly reapply later edits. An empty
   dirty set against the old base can hide an undo after submission.

Git exposes the basename, attempts, parent links, timestamps and persistent
history in addition to the public codec metadata. Abandoned files may
persist. Replacing both evidence and storage can hide rollback. This
trial offers no power-loss guarantee or recovery of lost unsaved edits.

#### Inspect a copy without entering a Git hash

Use [`json-vault-local-git`](#read-snapshots-without-unlocking) to check
the current revision and copy snapshot bytes without the vault password.
The configured parent and basename locate the repository. A matching
vault ID alone cannot authenticate the snapshot, grant access or locate
the repository.

Reserve the destination in the supervisor before inspection.
`git.inspect_encrypted(name, trust, password, schema, limits)` requires
the unlock password because it decrypts and validates the records.
It discards the unlocked key before returning an immutable `View` and
an observed `EncryptedHead`. Run this blocking call off the UI thread.
Select `InspectionTrust` from independent records.

- `Unidentified` is for first contact only. Confirm the source independently.
  Another vault can have the same schema and password.
- `Vault(vault_id)` checks the expected identity before password derivation.
  It cannot establish wrapping slot continuity or freshness.
- `Known(&remembered)` also checks the basename, schema and slot. Check
  any separately retained ID against `remembered.vault_id()` first. Compare
  the returned head with the remembered one. A difference requires review.
  Neither equality nor difference proves which snapshot is latest.

For routine editing, open the confirmed head directly. On conflict, keep
the draft and inspect with `Known`. Never retry in a weaker mode.
For a fresh association or a deliberate idle restore, default to cancel.
Preserve the old copy, evidence and edits. Exclude all writers before
offline replacement, close old handles and requalify at the same location.
Returning to the prior snapshot requires its complete preserved copy.

After explicit approval of the source and exact observed head, call
`git.open_encrypted(name, observed.vault_id(), &observed, password, schema, limits)`.
Supply the vault’s unlock password again. A changed head requires renewed
review even when the rows match. Before releasing the editor, atomically recheck the idle
reservation and record the selected baseline and new generation, preserving
prior evidence and edits. On failure discard the candidate editor. Block
both generations if recording is uncertain.

Keep `observed.to_bytes()` outside Git. `EncryptedHead::from_bytes` checks
syntax only. A head cannot settle an attempt. Inspection never clears a
pending operation, even if its target is visible. After a restore breaks
writer continuity, do not use `Stopped` to settle an old attempt.
A previously managed destination with missing evidence or unexplained
replacement stays inspection-only. Stop on contradictory evidence.
This trial has no durable draft cache. Unsaved edits can be lost on exit.

### In-memory input

Use synthetic data constructed in Rust. The loader accepts
`serde_json::Value` documents. Duplicate object members and original
number spellings cannot be checked after construction. Do not feed it
untrusted JSON through a parser that silently collapses duplicate names.
Pass a finite owned `Vec<(&str, Document)>` to the loader. Construct the
batch before the row count check. Even on early rejection, cleanup visits
all remaining values. Logical limits do not bound peak allocation.

Trial limits include 256 models, 256 fields per object, 4,096 total shape
nodes, 4,096 references and indexes combined, depth 8 including the root
and 256 UTF-8 bytes per name or ID.
Use nonempty text IDs and signed 64-bit integers. Each row allows 65,536
values and 1 MiB of compact JSON. A database allows 2 million
values, 64 MiB of decoded strings including keys and 64 MiB of compact
JSON. Up to 16 text indexes per model share a budget of 1 million entries
and 64 MiB of IDs, values and four framing bytes per entry.

## Choose a target

| Target | Prepare a standalone caller |
| --- | --- |
| Native Rust | Install stable Rust with Cargo and a linker for your platform. Create a binary crate with `cargo new catalog`. The catalog belongs in the application. |
| Rust on WASM | Install stable Rust with rustup. Run `rustup target add wasm32-unknown-unknown` and `cargo new --lib catalog_web`. Put the same catalog in that crate. A WASM host will call the compiled library. |

Each path prepares an independent caller project only.
The direct `Database` API needs no session, async runtime, browser storage,
Git repository, encryption setup or running server. The catalog example uses
`serde_json::json!` to construct synthetic documents in Rust.

## Save in memory

Use one owner for edits and share immutable views with readers. With the
default features, `Session::memory(schema, rows, limits)` validates the same
inputs as `Database::memory_with_limits`. Both `view()` and `saved()` start
with those rows. Protection stays `MemoryOnly` even after confirmation.
Closing the session loses the save destination. There is no restart recovery.

For example, given a batch of edits and a later batch that reverses them,

```rust
use json_vault::{Session, Settlement};

let mut session = Session::memory(schema, rows, limits)?;
session.apply(session.view().revision(), edits)?;
let submitted = session.view();
let id = session.prepare_save(submitted.revision())?.expect("changed rows");
session.apply(submitted.revision(), inverse)?;
assert!(!session.status().dirty);
session.publish_once(id.clone())?;
assert_eq!(session.resolve(id)?, Settlement::Confirmed);
assert!(session.status().dirty);
```

Confirmation makes the submitted rows the new clean `saved()` snapshot.
The inverse stays in `view()` as unsaved work. Held views keep their original
revision and dirty keys. With no later edits the two new views share a clean
revision. Use `session.update_many(query, callback)` with a query from the
current live view. A stale or foreign query fails before any callback.

If a return is lost, check `status().save` independently of `dirty`.

- With `Prepared(id)`, publish once or call `cancel_save(id)`. With
  `Pending(id)`, call `resolve(id)` and retry resolution on `Unresolved`.
  Editing remains available in both phases.
- With `Finishing(id, outcome)`, retry `resolve(id)` with the same ID after
  `HandoverIncomplete`. This finishes local installation without publishing
  again. Edits wait until installation completes.
- After installation, `Idle` returns. Recover the completed ID from
  `status().last`. You can repeat `resolve(id)`
  until another save is prepared. `Unchanged` and `Refused` preserve edits.
  Foreign or expired IDs return `Binding`. A conflicting operation returns `Busy`.

Each effective batch adds one journal entry. Exceeding 1,024 entries or
128 MiB of charged data rejects the entire edit with `Core(Error::LimitExceeded)`.
A clean `prepare_save` returns `None` and keeps inverse entries. While idle,
`session.discard(session.view().revision())` restores saved rows and clears the
journal. Confirmation releases only the submitted entries.

Run `just test-session` for the [caller](tests/session.rs) in the root and
[standalone consumer](tests/session-consumer/Cargo.toml), plus private
failure tests on native Rust and Node WASM. Both default suites include it.

## Build a library catalog

One **DB schema** covers every model in a vault. Here version 1 maps Author
to `authors` and Book to `books`. A book refers to its author by ID.
An edition lives inside its book. The catalog requires every field below
and rejects undeclared fields on load and on every write. This covers
the root, nested objects and objects inside arrays.

Copy the Rust blocks in order into `tests/walkthrough.rs`. Skip both the
separate one-match limits trial and the `thrillers` helper. Run
`just test`. The catalog uses the crate’s existing
`serde_json` dependency.

```rust
use json_vault::{Database, DbSchema, Edit, Error, Model, Type};
use serde_json::json;

fn catalog() -> Result<DbSchema, Error> {
    let author = Model::closed("authors")
        .primary_key("id", Type::Text)
        .required("name", Type::Text);

    let edition = Type::closed_object()
        .required("year", Type::Integer)
        .required("languages", Type::array(Type::Text));

    let book = Model::closed("books")
        .primary_key("id", Type::Text)
        .required_reference("authorId", "authors")
        .required("title", Type::Text)
        .required("genre", Type::Text)
        .required("stock", Type::Integer)
        .required("edition", edition)
        .index("authorId")
        .index("genre");

    DbSchema::new(1).add_model(author).add_model(book).build()
}
```

The schema version identifies the complete declaration. A **working
revision** identifies a particular state of the data. Editing stock changes
the revision while the schema stays at version 1. Each vault has its own
records, indexes and revisions, even when two vaults use this same schema.

### Load all collections together

Start a fallible Rust function and load the books before their authors.
The database checks references against the complete candidate. A missing
author, a string in place of a year or an undeclared field rejects the
whole load. No partly loaded collection becomes visible.

```rust
#[test]
fn run_catalog() -> Result<(), Error> {
    let schema = catalog()?;
    let rows = [
        ("books", json!({
            "id": "b1", "authorId": "a1", "title": "Tides",
            "genre": "Thriller", "stock": 3,
            "edition": {"year": 2024, "languages": ["en", "fr"]}
        })),
        ("books", json!({
            "id": "b2", "authorId": "a1", "title": "Wind",
            "genre": "Thriller", "stock": 0,
            "edition": {"year": 2025, "languages": ["en"]}
        })),
        ("authors", json!({"id": "a1", "name": "Ada"})),
        ("authors", json!({"id": "a2", "name": "Dev"})),
    ];
    let db = Database::memory(schema, rows.into())?;
```

This creates a clean in-memory baseline. For an empty catalog, pass an
empty vector (`vec![]`) instead. Importing rows into a live database is a separate
atomic edit. It must preserve unrelated records.

### Configure limits for one database

Keep `Database::memory` in the walkthrough. It uses
`json_vault::Limits::default()` so both books fit in one selection.

For a separate trial, use a fresh catalog schema and the same four input
rows. Load them with a one-match limit and check the result directly.

```rust
let limits = json_vault::Limits::default().max_matches(1);
let small = Database::memory_with_limits(schema, rows.into(), limits)?;
let books = small.collection("books")?;
let thrillers = books.find().where_eq("genre", "Thriller").collect();
assert!(matches!(thrillers, Err(Error::LimitExceeded)));
assert!(books.get("b1")?.is_some());
```

| Setter | Default | Inclusive range for synthetic trials |
|---|---:|---:|
| `max_rows` across all collections | 100,000 | 1–200,000 |
| `max_matches` per selection | 10,000 | 1–20,000 |
| `max_selection_bytes` in compact UTF-8 JSON bytes | 8,388,608 | 1–16,777,216 |

These defaults and maxima are provisional. Set limits in trusted application
code. Each setter replaces only its own value. The constructor checks the
final settings before inspecting rows and returns `InvalidLimits` for any
out-of-range value. The database and its views keep those settings for
their lifetime. Raising one limit leaves all other checks in force,
including the fixed operation count for `apply`.

### Read a book and find its author’s books

A collection from `db.view()` stays pinned to a read-only snapshot. A live
collection from `db.collection(...)` reads the latest published state on
each lookup. Both expose `get(id) -> Result<Option<Document>, Error>`.
A hit gives you an owned copy. A miss returns `Ok(None)`. This move needs
both books, so the caller turns either missing book into an error.

```rust
    let original = db.view();
    let books = original.collection("books")?;
    let mut first = books.get("b1")?.ok_or(Error::Missing)?;
    let mut second = books.get("b2")?.ok_or(Error::Missing)?;
    let by_ada = books.find().where_eq("authorId", "a1").collect()?;

    assert!(by_ada == [first.clone(), second.clone()]);
    let live_books = db.collection("books")?;
    let selected = live_books.find().where_eq("genre", "Thriller");
```

The first lookup returns *Tides*. Changing the copy has no effect until
a write succeeds. Calling `find()` pins its source revision without locking
out writers. Collecting a held query later still reads that revision.

### Indexed reads available now

This helper is a separate example for either target. Keep its imports
separate from the catalog walkthrough.

```rust
use json_vault::{Database, Document, Error};

fn thrillers(db: &Database) -> Result<Vec<Document>, Error> {
    let books = db.collection("books")?;
    books.find().where_eq("genre", "Thriller").collect()
}
```

A live collection sees the latest published state on each lookup.
A view stays pinned. Either query keeps its snapshot alive after the
database and collection handles drop.
A missing value returns an empty vector.

### Query limits

Use one `where_eq` on a required top-level field with a single-field index.
Here `authorId` compares a reference ID and `genre` compares ordinary text.
Compare decoded strings by unsigned UTF-8 bytes without case folding or
normalization. Reads and callbacks follow ascending ID order by those same
bytes, so *Tides* comes before *Wind*.

The method takes strings only. Other argument types fail to compile.
At `collect()`, argument errors take precedence in this order.

1. Any field name above 256 UTF-8 bytes or value above 1 MiB returns
   `LimitExceeded`, including on a second or later filter.
2. Missing or repeated filters and unsupported fields return
   `UnsupportedQuery`. There is no fallback scan.
3. For an indexed reference, an empty ID returns `InvalidBound` and an
   ID above 256 UTF-8 bytes returns `LimitExceeded`. Ordinary text may be empty.

The loader builds ordered ID lists for each indexed value. Each list
tracks the total compact JSON size of its complete rows including IDs,
excluding array framing. Exceeding either configured selection limit
returns `LimitExceeded` before reading or copying any document.

`update_many` checks the same selection limits, then applies the byte limit
again to all outputs including unchanged documents. Each output must still fit 1 MiB.
Sorting, skip, limit and other comparisons are deferred.

### Move both books and remove their former author

Deleting Ada alone would leave two dangling references. Change both complete
documents and remove Ada in one operation against the original revision.
Dev already exists. Only this caller writes to the catalog in this example.

```rust
    first["authorId"] = "a2".into();
    second["authorId"] = "a2".into();
    let moved = db.apply(original.revision(), vec![
        Edit::replace("books", "b1", first),
        Edit::replace("books", "b2", second),
        Edit::delete("authors", "a1"),
    ])?;
```

The result pairs `moved.changed` (3) with `moved.revision`. A fresh read at
that revision finds both books under Dev and no author named Ada. The
original view still shows Ada’s two books. Validation sees the final state
regardless of mutation order. Either all three changes take effect or none do.

Pass an owned `Vec<Edit>`. Each target can occur only once per batch.

- `Edit::put(collection, document)` inserts or replaces the complete
  document using the model’s declared primary key.
- `Edit::replace(collection, id, document)` requires an existing document
  with the same ID. A missing target returns `Error::Missing`.
- `Edit::delete(collection, id)` removes one document. An absent ID is a no-op.

A concurrent writer returns `Busy`. An old revision or one from a different
database returns `Stale`, even on an empty batch. A no-op keeps the revision.
A changed batch always gets a fresh revision. `db.view().dirty_keys()`
returns owned collection and ID pairs that differ from the loaded data.
Restoring a row to its original value clears that key.

Each batch allows 100,000 operations and 64 MiB total for collection
names, target IDs and complete compact JSON, including unchanged inputs
and missing deletes. A put also counts its ID as a target. The resulting
database must still fit the load limits. Only changed rows need document
validation. Incoming link counts protect references from unchanged rows.

Snapshots share unchanged documents. A changed batch copies the table
directory, index handles, existing dirty keys and the primary map of
each edited table. Changing an index can also copy its bucket map and
the IDs in affected buckets. A size-only change shares those ID sets.
Moving one reference also copies the destination collection’s entire
incoming-count map, one entry per distinct referenced ID. The primary
map copy grows with the number of rows in the edited table. Both costs
apply even without a retained view. The database keeps the loaded
baseline for comparison.

### Edit a filtered selection

The earlier `selected` query pinned the revision before the move. Trying
to write through it now must fail as stale before any callback runs, even
though the same two books still match. Start a fresh selection explicitly.

```rust
    let stale = selected.update_many(|book| {
        book["stock"] = 1.into();
        Ok(())
    });
    assert!(matches!(stale, Err(Error::Stale)), "expected stale selection");

    let before = db.view();
    let orders = live_books.find().where_eq("genre", "Thriller");
    let sale = orders.update_many(|book| {
        let stock = book["stock"].as_i64().ok_or(Error::Callback("invalid stock"))?;
        if stock <= 0 {
            return Err(Error::Callback("out of stock"));
        }
        book["stock"] = (stock - 1).into();
        Ok(())
    });
    assert!(
        matches!(sale, Err(Error::Callback("out of stock"))),
        "expected the stock check to reject the sale"
    );

    let after = db.view();
    let held = before.collection("books")?;
    let fresh = after.collection("books")?;
    let held_book = held.get("b1")?.ok_or(Error::Missing)?;
    let fresh_book = fresh.get("b1")?.ok_or(Error::Missing)?;
    let held_stock = held_book["stock"].as_i64();
    let fresh_stock = fresh_book["stock"].as_i64();
    assert!(held_stock == Some(3) && fresh_stock == Some(3), "stock changed");
    let held_index = held.find().where_eq("authorId", "a2").collect()?;
    let fresh_index = fresh.find().where_eq("authorId", "a2").collect()?;
    let revision = after.revision();
    let dirty = after.dirty_keys();
    assert!(held_index == fresh_index && fresh_index.len() == 2);
    assert!(revision == moved.revision && dirty == before.dirty_keys());
```

The first callback privately changes stock from 3 to 2. *Wind* has
stock 0, so the second callback fails. Inspect the result without logging
documents.

| Observation | After the failed sale |
| --- | --- |
| `held_stock` and `fresh_stock` | Both return `Some(3)`. |
| Fresh lookup of `b2` | Stock remains 0. |
| `held_index` and `fresh_index` | Both return `b1`, then `b2`, with stock 3 and 0. |
| `revision` | Still `moved.revision`. |
| `dirty` | Only `books/b1`, `books/b2` and deleted `authors/a1` differ from the baseline. |

Now restock the same selection in a new operation.

```rust
    let restocked = live_books.find()
        .where_eq("genre", "Thriller")
        .update_many(|book| {
            book["stock"] = 4.into();
            Ok(())
        })?;
    assert_eq!(restocked.changed, 2);
    let unchanged = live_books.find()
        .where_eq("genre", "Thriller")
        .update_many(|book| {
            book["stock"] = 4.into();
            Ok(())
        })?;
    assert!(unchanged.changed == 0 && unchanged.revision == restocked.revision);
    Ok(())
}
```

The result pairs `restocked.changed` (2) with `restocked.revision`. A fresh
read shows stock 4 on both books. Repeating the assignment changes zero
records and keeps the revision.

`update_many` is a standalone atomic operation. It selects IDs once at the
pinned revision, even if a callback changes the indexed field used to find
them. Each callback receives a private document and must preserve its ID.
An unfiltered or paginated write, an oversized selection, a callback error
or a validation failure rejects the operation. Keep I/O out of callbacks.
The database cannot undo external side effects. It must never retry the
callback implicitly.

The writer holds exclusive access through publication. Reads inside a
callback see only published data. A nested write to the same database
returns `Busy` immediately. Propagating that error aborts the outer batch.

Queries from `db.view()` always reject updates with `ReadOnly`. A live
query checks `Busy` then `Stale` before inspecting its predicate. Changing
or removing the ID returns `Document`. The first callback error or invalid
output stops iteration. Cross-record checks run on the combined candidate.
After an error, a fresh query can use the unchanged revision.

Use trusted callbacks and return `Error::Callback` with a static label
free of document data. Panics propagate. If a native caller catches an
unwinding callback panic, the private batch is dropped, the published
snapshot stays intact and a later writer can proceed. There is no panic
recovery guarantee on WASM or with aborting panics.

## When unchanged documents matter

A transformation callback proposes edits. Validators decide whether the
combined result is valid. The current SDK checks document shapes, keys,
limits and references. Custom validators and unique secondary indexes
below are planned.
Never execute code loaded from a vault.

- Loading or replacing the database checks the entire candidate, including
  indexes, references and database-wide rules. Changing the schema or a
  validator also requires full validation.
- With stable rules, changing one title runs the record validator for that
  book once and skips unchanged peers. Reuse a field check only when its
  inputs are unchanged. Index maintenance can still require other work.
- Check old and new index keys. A unique key can collide with an untouched
  book. Deleting an author must check incoming references from unchanged
  books. Reassigning both books together makes the deletion valid.
- If a database rule requires author `a2`, deleting that author must
  fail even when no book references it and no surviving record changes.
  Run a database validator with unknown dependencies on every changed
  batch. It may inspect all rows.

Dirty keys describe differences from the baseline. Restoring a document’s
original value can make it clean again. Closing a memory-only database
loses unsaved edits.

## Planned layers

The diagram follows a future save. The catalog above stops at the
in-memory database. Reads from storage travel in the opposite direction.

```text
                      Application
                           │
                    JSON Vault SDK
                           │
                   In-memory database
                           │
                    Working / Session
                           │
                      Serialization
                           │
                    Encryption codec
                           │
                   Persistence adapter
                    ┌──────┴──────┐
                    │             │
                 Local Git     Remote
                                  │
                           ─── Network ───
                                  │
                       JSON Vault Server SDK
                                  │
                           Authentication
                                  │
                            Authorization
                                  │
                         Persistence adapter
                           ┌──────┴──────┐
                           │             │
                        Local Git      Other
```

1. **Local Git trials.** The [plaintext](#plaintext-desktop-storage-trial)
   and [encrypted](#encrypted-desktop-storage-trial) desktop trials verify the
   current snapshot before exposing a clean view. Both use synthetic data.
   The encrypted reader rejects plaintext.
2. **Planned local recovery.** Optional recovery will keep
   a verified base and private journal of concrete edits. Rejected edits
   and no-ops add no entry. A protected edit can still be unsaved.
3. **Remote storage and synchronization.** A native server SDK and the
   reference server `jvd` will authenticate devices, authorize each vault
   operation and conditionally store serialized payloads. Clients remain
   responsible for validating documents. Local use needs no HTTP listener.
   Offline synchronization and conflict handling are separate work.
