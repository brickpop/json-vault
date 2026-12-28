# JSON Vault

JSON Vault is an in-memory database for Rust and WebAssembly. Native
apps can save it in a local bare Git repository, plain or encrypted. Build a closed schema, load all collections together with
`Database::memory`, then use `collection` and `get` on the database or
a view. Use `find().where_eq(field, value).collect()` for an indexed text,
date, decimal or reference lookup. Results are owned copies. Use `apply` to publish
an atomic batch against a view’s revision. Use `update_many` on a live query to edit its
matches together. Both paths check the revision and publish once.

## Keep a vault on disk

Use an existing private parent directory. Links above the vault are allowed.
Keep the vault folder itself and its contents free of symbolic links. Create
once, then open the same path on later runs. You can clone the schema for
each open. A handle keeps the resolved parent path even if a link above
the vault changes.

```rust
use json_vault::{DbSchema, Edit, Model, ObjectFormat, Options, Type, Vault};
use serde_json::json;

let schema = DbSchema::new(1)
    .add_model(Model::closed("notes")
        .primary_key("id", Type::Text)
        .required("text", Type::Text))
    .build().unwrap();

let path = std::path::Path::new("notes.git");
let vault = Vault::create(path, schema.clone(), Options::plain(), ObjectFormat::default()).unwrap();
let db = vault.db();
let row = json!({"id":"n1", "text":"Buy bread"});
db.apply(db.view().revision(), vec![Edit::put("notes", row)]).unwrap();
let saved = vault.save().unwrap();
drop(vault);

let reopened = Vault::open(path, schema, Options::plain()).unwrap();
assert_eq!(reopened.head(), saved);
```

Edits stay in memory until you call `save()`. Closing loses unsaved edits.
`changes()` returns the net edits since open or save. `discard()` restores
that base in memory. A save takes a snapshot, so edits made during the
save remain pending. A clean save returns the existing commit ID.
Run disk operations away from the UI thread.

- On `Busy`, retry after the current operation finishes.
- On `Conflict`, reopen and review `old.changes()`. Convert each change
  with `Edit::from` and apply the batch against the fresh revision.
  Check for competing edits first. A put replaces the whole row. A
  reference may now point to a deleted row.
- On `Io` from save, reopen and inspect the head. The commit may already
  be visible. A successful save flushes files and, except on Windows,
  directories. Save skips reading unchanged collections. Damage to one of
  those files after open can go unnoticed until the next open. Process
  interruption is tested. Power loss is untested.

On Linux and macOS, creation and saves try to keep folders private (0700),
mutable files at 0600 and read-only Git objects at 0400. After verification,
open tries to remove group and other access from the vault folder, then
its contents. The library never grants permissions. If a permission change
fails, the operation continues and other users may still have access.
Open refuses symbolic links and special files inside the vault.

Hard-linked files keep their permissions because changing them would
also affect the other copy. Use `git clone --bare --no-hardlinks` for
a private independent copy. On Windows, use a private profile directory.
The library leaves Windows permissions alone.

Use `Options::password(password)` for encryption at creation and again
at open. Use random row IDs. Collection names, row IDs,
sizes, which rows changed, schema version and fingerprint, author, dates
and history remain visible. Authentication detects content changes but
cannot distinguish a valid older backup from the latest version. Plain
file digests detect accidental damage only.

### Git and backups

SHA-256 is the default. Choose `ObjectFormat::Sha1` for compatibility.
The parent link in that case relies on SHA-1. Set `options.author` to
choose the commit identity. The default is `JSON Vault <vault@localhost>`.
Inspect a plain vault with `git log` and `git show main:notes.jsonl`
from inside the repository.

Each save stores a whole file per changed collection. History can grow
quickly. With all apps closed, run `git gc` to compact it. Pushes and
backups via `git clone --bare` are safe. Close all apps before copying
the directory or running **any Git command that writes to the vault**,
including fetches and fast-forward pulls. Git ignores `vault.lock` and a
save may remove a Git writer's `main.lock` as abandoned. Never rebase,
amend or merge encrypted history. These operations break authenticated
parent links. Protect the directory from concurrent manual changes.

### Upgrade a data schema

Start with complete models. Add a version for each change. Keep released
versions intact so opening can check the stored models before running any
conversion. Creation and in-memory databases use the latest models.

```rust
let v1 = DbSchema::new(1)
    .add_model(Model::closed("books")
        .primary_key("id", Type::Text)
        .required("title", Type::Text))
    .build()?;
let v2 = DbSchema::from(&v1)
    .version(2)
    .rename_field("books", "title", "name")
    .change_model("books", |m| m.index("name").required("read", Type::Boolean))
    .build()?;
```

Renames happen first. Use the new names in subsequent changes and wait
until the next version to reuse a removed name. New fields start empty.
For changed types or references, or fields without an empty value such as
dates, supply `change_rows` in that version. It sees the old values,
including fields about to be dropped. Reject unknown values, preserve the
row ID and change only the row. Each version must pass validation before
the next one runs. Test upgrades from every released version.

Use `DbSchema::from(&v1).restate(2)` to list complete models again.
Omitting a field or collection removes it. A missed rename loses live
values on the next save.

Keep every released version. The fingerprint includes the version, models,
renames, collections with row conversions and the predecessor fingerprint.
It excludes callback code. Correct mistakes in a new version. Editing
a released declaration or starting a new chain at the same number can
prevent that version and every later version from opening.

Opening leaves the saved data unchanged. The next save records the
upgrade even with no edits and encrypts all rows again for encrypted
vaults. Upgrade changes do not appear in `changes()`.

## Build and test

Install stable Rust with Cargo, rustfmt, Clippy, a native linker, Git with SHA-256 support, Node.js
and just. Then run these commands from the repository root.

```sh
rustup target add wasm32-unknown-unknown
just check
just test
just build
```

The database builds and runs on the host and WebAssembly. Node runs the
WebAssembly tests and reports failures through its exit status. The
disk API and its tests run on native
targets only.

### In-memory input

The loader accepts `serde_json::Value` documents. Duplicate object members and original
number spellings cannot be checked after construction. Do not feed it
untrusted JSON through a parser that silently collapses duplicate names.
Pass a finite owned `Vec<(&str, Document)>` to the loader. Construct the
batch before the row count check. Even on early rejection, cleanup visits
all remaining values. Logical limits do not bound peak allocation.

Collection names must contain 1–64 lowercase ASCII letters, digits,
underscores or hyphens. Windows reserves `con`, `prn`, `aux`, `nul`,
`com0` through `com9` and `lpt0` through `lpt9`. These names are rejected
on every platform.

Schema limits include 256 fields per object, 4,096 total shape
nodes, 4,096 references and indexes combined, depth 8 including the root
and 256 UTF-8 bytes per field name or ID.
Use nonempty text IDs and signed 64-bit integers. Boolean fields hold JSON
booleans. Date fields hold calendar strings in `YYYY-MM-DD` form. Decimal
fields hold strings such as `-12.50`, without exponents. Dates and decimals
support exact text indexes and queries. Decimal `1.5` does not match `1.50`.
Leading zeros and negative zero are rejected. The application does decimal math.
Each row allows 65,536 values and 1 MiB of compact JSON. A database allows
20 million values, 256 MiB of decoded strings including keys and 256 MiB of
compact JSON. Up to 16 text, date or decimal indexes per model share a budget
of 16 million entries and 256 MiB of IDs, values and framing bytes.

## Choose a target

| Target | Prepare a standalone caller |
| --- | --- |
| Native Rust | Install stable Rust with Cargo and a linker for your platform. Create a binary crate with `cargo new catalog`. The catalog belongs in the application. |
| Rust on WASM | Install stable Rust with rustup. Run `rustup target add wasm32-unknown-unknown` and `cargo new --lib catalog_web`. Put the same catalog in that crate. A WASM host will call the compiled library. |

## Build a library catalog

One **DB schema** covers every model in a vault. Here version 1 maps Author
to `authors` and Book to `books`. A book refers to its author by ID.
An edition lives inside its book. The catalog requires every field below
and rejects undeclared fields on load and on every write. This covers
the root, nested objects and objects inside arrays.

Copy the Rust blocks in order into `tests/walkthrough.rs`. Skip both the
separate one-match limits example and the `thrillers` helper. Run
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

For a separate example, use a fresh catalog schema and the same four input
rows. Load them with a one-match limit and check the result directly.

```rust
let limits = json_vault::Limits::default().max_matches(1);
let small = Database::memory_with_limits(schema, rows.into(), limits)?;
let books = small.collection("books")?;
let thrillers = books.find().where_eq("genre", "Thriller").collect();
assert!(matches!(thrillers, Err(Error::LimitExceeded)));
assert!(books.get("b1")?.is_some());
```

| Setter | Default | Inclusive range |
|---|---:|---:|
| `max_rows` across all collections | 100,000 | 1–1,000,000 |
| `max_matches` per selection | 10,000 | 1–1,000,000 |
| `max_selection_bytes` in compact UTF-8 JSON bytes | 8,388,608 | 1–67,108,864 |

These defaults and maxima are provisional. Set limits in trusted application
code. Each setter replaces only its own value. The constructor checks the
final settings before inspecting rows and returns `InvalidLimits` for any
out-of-range value. The database and its views keep those settings for
their lifetime. Raising one limit leaves all other checks in force.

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

### Read and page collections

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

`find().collect()` returns all matching rows in ID order, even without a filter,
or `LimitExceeded` with no partial result. For consistent pages, start with
`let view = db.view(); let books = view.collection("books")?;`. The first page is
`books.find().iter()?.take(50).collect::<Vec<_>>()`. The next page is
`books.find().after(last_id).iter()?.take(50).collect::<Vec<_>>()`.
Rust's `skip` can jump to an offset before `take`. `iter()` has no result
limit and yields owned rows lazily. Its `count()` counts IDs without copying
documents. A held cursor keeps its pinned version in memory and does not see
later edits. Take all pages from one `db.view()` to keep them consistent.

### Query limits

For indexed filtering, use one `where_eq` on a required top-level field with a
single-field index.
Here `authorId` compares a reference ID and `genre` compares ordinary text.
Compare decoded strings by unsigned UTF-8 bytes without case folding or
normalization. Reads and callbacks follow ascending ID order by those same
bytes, so *Tides* comes before *Wind*.

`where_eq` takes strings only. Other argument types fail to compile.
`collect()` and `iter()` validate the filter and cursor before returning rows.
An absent filter lists every row. A repeated filter or an unsupported field
returns `UnsupportedQuery`; there is no fallback scan for unsupported fields.
A field name above 256 UTF-8 bytes or value above 1 MiB returns
`LimitExceeded`, including on a repeated filter. For an indexed reference,
an empty ID returns `InvalidBound` and an ID above 256 UTF-8 bytes returns
`LimitExceeded`. Ordinary text may be empty. `after("")` returns
`InvalidBound`, an `after` ID above 256 bytes returns `LimitExceeded`, and a
repeated valid `after` returns `UnsupportedQuery`.

The loader builds ordered ID lists for each indexed value. Each list
tracks the total compact JSON size of its complete rows including IDs,
excluding array framing. Exceeding either configured selection limit in
`collect()` returns `LimitExceeded` before copying any document. `iter()`
has no selection limit; use Rust's `skip` and `take` to choose a page.

`update_many` requires a filter and refuses `after`. It checks the same
selection limits, then applies the byte limit again to all outputs including
unchanged documents. Each output must still fit 1 MiB. Sorting beyond ID
order and other comparisons are deferred.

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
A changed batch always gets a fresh revision.

An edit batch may delete old rows and insert new ones in one operation. The
resulting database must fit the row and byte budgets. Only changed rows need
document validation. Incoming link counts protect references from unchanged
rows.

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
    assert!(held_index == fresh_index && fresh_index.len() == 2);
    assert!(revision == moved.revision);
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
