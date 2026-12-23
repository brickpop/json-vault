//! Synthetic in-memory exports only. The fixed bytes and inputs live in tests/.
use super::{Candidate, Failure, Genesis, Parent, VerifiedBase, open, trace};
use crate::{
    Database, DbSchema, Document, Edit, Limits, Model, Revision, Type, bytes::MemoryFiles,
};
use serde_json::json;
use std::cell::Cell;

const EVIDENCE: [u8; 32] = [7; 32];
const AUTHORS: &[u8] = include_bytes!("tests/authors.jsonl");

fn password() -> String {
    "codec-fixture-only".into()
}

fn catalog() -> DbSchema {
    let books = Model::closed("books")
        .primary_key("id", Type::Text)
        .required("title", Type::Text)
        .required_reference("authorId", "authors")
        .index("authorId");
    let authors = Model::closed("authors")
        .primary_key("id", Type::Text)
        .required("name", Type::Text);
    DbSchema::new(1)
        .add_model(books)
        .add_model(authors)
        .build()
        .unwrap()
}

fn book(id: &str, title: &str) -> Document {
    json!({"title":title,"id":id,"authorId":"a1"})
}

fn source() -> Database {
    Database::memory(
        catalog(),
        vec![
            ("books", book("b2", "Waves")),
            ("books", book("b1", "Draft")),
            ("authors", json!({"name":"Ada","id":"a1"})),
        ],
    )
    .unwrap()
}

fn approve(collection: &str, id: &str) -> bool {
    matches!(
        (collection, id),
        ("authors", "a1") | ("books", "b1" | "b2" | "b3" | "b4")
    )
}

fn reopen(vault: [u8; 16], parent: Parent, files: &MemoryFiles) -> (Database, VerifiedBase) {
    let (db, base) = open(
        vault,
        password(),
        catalog(),
        Limits::default(),
        parent,
        files,
    )
    .unwrap();
    assert!(db.view().dirty_keys().is_empty());
    (db, base)
}

fn check(db: &Database, expected: &[Document]) {
    let authors = db.collection("authors").unwrap();
    assert!(authors.get("a1").unwrap() == Some(json!({"id":"a1","name":"Ada"})));
    let books = db.collection("books").unwrap();
    assert!(books.find().where_eq("authorId", "a1").collect().unwrap() == expected);
    for row in expected {
        assert!(books.get(row["id"].as_str().unwrap()).unwrap().as_ref() == Some(row));
    }
}

fn edit(db: &Database, id: &str, title: &str) {
    let out = db
        .apply(
            db.view().revision(),
            vec![Edit::replace("books", id, book(id, title))],
        )
        .unwrap();
    assert_eq!(out.changed, 1);
}

fn counts(seals: usize, outputs: usize) {
    assert_eq!(trace::seals(), seals);
    assert_eq!(trace::outputs(), outputs);
}

fn matches_vector(candidate: &Candidate, manifest: &[u8], books: &[u8]) {
    let files = candidate.files();
    assert!(files.manifest == manifest);
    assert_eq!(files.blobs.len(), 2);
    assert!(files.blobs[0] == AUTHORS);
    assert!(files.blobs[1] == books);
}

#[test]
fn golden() {
    trace::reset();
    trace::fixed(|| {
        let keys = Genesis::new(password()).unwrap();
        let vault = keys.id();
        assert!(vault == [1; 16]);
        let first = keys.encode(&source().view(), approve).unwrap();
        counts(3, 3);
        matches_vector(
            &first,
            include_bytes!("tests/genesis.json"),
            include_bytes!("tests/genesis.jsonl"),
        );
        let (db, base) = reopen(vault, Parent::Genesis, first.files());
        edit(&db, "b1", "Tides");
        let child = base
            .encode(db.view().revision(), EVIDENCE, approve)
            .unwrap()
            .unwrap();
        counts(4, 6);
        matches_vector(
            &child,
            include_bytes!("tests/child.json"),
            include_bytes!("tests/child.jsonl"),
        );
        let (fresh, _) = reopen(vault, Parent::Evidence(EVIDENCE), child.files());
        check(&fresh, &[book("b1", "Tides"), book("b2", "Waves")]);
    });
    trace::passed(|| {});
}

fn no_change(db: &Database, base: &VerifiedBase) {
    trace::reset();
    assert!(
        base.encode(db.view().revision(), EVIDENCE, approve)
            .unwrap()
            .is_none()
    );
    counts(0, 0);
}

fn stale(base: &VerifiedBase, revision: Revision) {
    trace::reset();
    let result = base.encode(revision, EVIDENCE, |_, _| {
        panic!("approval before revision check")
    });
    assert!(matches!(result, Err(Failure::Stale)));
    counts(0, 0);
}

#[test]
fn round_trip() {
    trace::reset();
    let keys = Genesis::new(password()).unwrap();
    let vault = keys.id();
    let original = source();
    let first = keys.encode(&original.view(), approve).unwrap();
    counts(3, 3);
    let (db, base) = reopen(vault, Parent::Genesis, first.files());
    check(&db, &[book("b1", "Draft"), book("b2", "Waves")]);
    no_change(&db, &base);
    let saved = db.view();
    stale(&base, original.view().revision()); // Equal contents, different owner.
    {
        let other = source();
        other
            .apply(
                other.view().revision(),
                vec![
                    Edit::delete("books", "b2"),
                    Edit::put("books", book("b3", "North")),
                ],
            )
            .unwrap();
        let keys = Genesis::new(password()).unwrap();
        let other_id = keys.id();
        assert!(other_id != vault);
        let wire = keys.encode(&other.view(), approve).unwrap();
        let (foreign, _foreign_base) = reopen(other_id, Parent::Genesis, wire.files());
        edit(&foreign, "b1", "South");
        check(&foreign, &[book("b1", "South"), book("b3", "North")]);
        stale(&base, foreign.view().revision());
    }
    assert_eq!(db.view().revision(), saved.revision());
    check(&db, &[book("b1", "Draft"), book("b2", "Waves")]);
    no_change(&db, &base);
    edit(&db, "b1", "Tides");
    stale(&base, saved.revision());
    stale(&base, original.view().revision());
    drop(original);
    // The approval callback advances the live database after the submission is pinned.
    let calls = Cell::new(0);
    let child = base
        .encode(db.view().revision(), EVIDENCE, |collection, id| {
            if calls.get() == 0 {
                edit(&db, "b2", "Later");
            }
            calls.set(calls.get() + 1);
            approve(collection, id)
        })
        .unwrap()
        .unwrap();
    assert_eq!(calls.get(), 3);
    counts(1, 3);
    check(&db, &[book("b1", "Tides"), book("b2", "Later")]);
    let before = &first.files().blobs;
    let after = &child.files().blobs;
    assert!(before[0] == after[0]);
    fn lines(bytes: &[u8]) -> Vec<&[u8]> {
        bytes.split_inclusive(|b| *b == b'\n').collect()
    }
    let old = lines(&before[1]);
    let new = lines(&after[1]);
    assert_eq!((old.len(), new.len()), (2, 2));
    assert!(old[0] != new[0] && old[1] == new[1]);
    drop((db, base, saved, first));

    let (fresh, next) = reopen(vault, Parent::Evidence(EVIDENCE), child.files());
    check(&fresh, &[book("b1", "Tides"), book("b2", "Waves")]);
    edit(&fresh, "b1", "Draft");
    edit(&fresh, "b1", "Tides");
    assert!(fresh.view().dirty_keys().is_empty());
    no_change(&fresh, &next);

    fresh
        .apply(
            fresh.view().revision(),
            vec![
                Edit::delete("authors", "a1"),
                Edit::delete("books", "b1"),
                Edit::delete("books", "b2"),
            ],
        )
        .unwrap();
    let empty = next
        .encode(fresh.view().revision(), [8; 32], approve)
        .unwrap()
        .unwrap();
    counts(0, 3);
    assert_eq!(empty.files().blobs.len(), 2);
    assert!(empty.files().blobs.iter().all(Vec::is_empty));
    let (again, _) = reopen(vault, Parent::Evidence([8; 32]), empty.files());
    assert!(
        again
            .collection("authors")
            .unwrap()
            .get("a1")
            .unwrap()
            .is_none()
    );
    assert!(
        again
            .collection("books")
            .unwrap()
            .find()
            .where_eq("authorId", "a1")
            .collect()
            .unwrap()
            .is_empty()
    );
    trace::passed(|| {});
}

// Verify every decision in order without printing identifiers on failure.
fn deny_last<'a>(calls: &'a Cell<usize>, books: &'a [&str]) -> impl Fn(&str, &str) -> bool + 'a {
    move |collection, id| {
        let i = calls.get();
        let expected = if i == 0 {
            ("authors", "a1")
        } else {
            ("books", books[i - 1])
        };
        assert!((collection, id) == expected);
        calls.set(i + 1);
        let allowed = approve(collection, id) && id != books[books.len() - 1];
        assert_eq!(allowed, i < books.len());
        allowed
    }
}

fn denied<T>(result: Result<T, Failure>, calls: usize, expected: usize) {
    assert!(matches!(result, Err(Failure::DisclosureDenied)));
    assert_eq!(calls, expected);
    counts(0, 0);
}

#[test]
fn deny_last_genesis_id() {
    let db = source();
    let pinned = db.view();
    let keys = Genesis::new(password()).unwrap();
    let refused = keys.id();
    let calls = Cell::new(0);
    trace::reset();
    let result = keys.encode(&pinned, deny_last(&calls, &["b1", "b2"]));
    denied(result, calls.get(), 3);
    assert_eq!(db.view().revision(), pinned.revision());
    let retry = Genesis::new(password()).unwrap();
    let vault = retry.id();
    assert!(vault != refused);
    let first = retry.encode(&pinned, approve).unwrap();
    counts(3, 3);
    let (fresh, _) = reopen(vault, Parent::Genesis, first.files());
    check(&fresh, &[book("b1", "Draft"), book("b2", "Waves")]);
}

fn refuse_then_retry(
    initial: &Database,
    edits: Vec<Edit>,
    ids: &[&str],
    expected: &[Document],
    changed: usize,
) {
    let keys = Genesis::new(password()).unwrap();
    let vault = keys.id();
    let first = keys.encode(&initial.view(), approve).unwrap();
    let files = first.files();
    let prior = (files.manifest.clone(), files.blobs.clone());
    let (db, base) = reopen(vault, Parent::Genesis, files);
    let saved = db.view();
    let revision = db.apply(saved.revision(), edits).unwrap().revision;
    let calls = Cell::new(0);
    trace::reset();
    let result = base.encode(revision.clone(), EVIDENCE, deny_last(&calls, ids));
    denied(result, calls.get(), expected.len() + 1);
    assert_eq!(db.view().revision(), revision);
    check(&db, expected);
    assert!(files.manifest == prior.0 && files.blobs == prior.1);
    assert!(saved.dirty_keys().is_empty());
    let candidate = base.encode(revision, EVIDENCE, approve).unwrap().unwrap();
    counts(changed, 3);
    assert!(candidate.files().blobs[0] == prior.1[0]);
    let (fresh, _) = reopen(vault, Parent::Evidence(EVIDENCE), candidate.files());
    check(&fresh, expected);
    let (original, _) = reopen(vault, Parent::Genesis, files);
    let prior_books = initial
        .collection("books")
        .unwrap()
        .find()
        .where_eq("authorId", "a1")
        .collect()
        .unwrap();
    check(&original, &prior_books);
}

#[test]
fn deny_last_imported_id() {
    refuse_then_retry(
        &source(),
        vec![
            Edit::put("books", book("b4", "North")),
            Edit::put("books", book("b3", "South")),
        ],
        &["b1", "b2", "b3", "b4"],
        &[
            book("b1", "Draft"),
            book("b2", "Waves"),
            book("b3", "South"),
            book("b4", "North"),
        ],
        2,
    );
}

#[test]
fn deny_last_single_insert() {
    refuse_then_retry(
        &source(),
        vec![Edit::put("books", book("b3", "South"))],
        &["b1", "b2", "b3"],
        &[
            book("b1", "Draft"),
            book("b2", "Waves"),
            book("b3", "South"),
        ],
        1,
    );
}

#[test]
fn deny_reused_sibling_after_single_edit() {
    refuse_then_retry(
        &source(),
        vec![Edit::replace("books", "b1", book("b1", "Tides"))],
        &["b1", "b2"],
        &[book("b1", "Tides"), book("b2", "Waves")],
        1,
    );
}

#[test]
fn deny_insert_after_replacement() {
    let initial = source();
    initial
        .apply(initial.view().revision(), vec![Edit::delete("books", "b2")])
        .unwrap();
    refuse_then_retry(
        &initial,
        vec![
            Edit::replace("books", "b1", book("b1", "Tides")),
            Edit::put("books", book("b2", "North")),
        ],
        &["b1", "b2"],
        &[book("b1", "Tides"), book("b2", "North")],
        2,
    );
}
