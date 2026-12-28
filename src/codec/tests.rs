use super::*;
use crate::{Document, Edit, Error, Model, Type};
use serde_json::json;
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

fn vector(child: bool) -> Image {
    let (manifest, books): (&[u8], &[u8]) = if child {
        (
            include_bytes!("tests/child.json"),
            include_bytes!("tests/child.jsonl"),
        )
    } else {
        (
            include_bytes!("tests/genesis.json"),
            include_bytes!("tests/genesis.jsonl"),
        )
    };
    Image {
        manifest: manifest.to_vec(),
        blobs: vec![AUTHORS.to_vec(), books.to_vec()],
    }
}

#[test]
fn golden() {
    for (child, title) in [(false, "Draft"), (true, "Tides")] {
        let image = vector(child);
        let parent = child.then_some(EVIDENCE);
        let (db, _) = open(
            [1; 16],
            password(),
            catalog(),
            Limits::default(),
            parent,
            &image,
        )
        .unwrap();
        check(&db, &[book("b1", title), book("b2", "Waves")]);
    }
}

#[test]
fn round_trip() {
    let keys = Keys::new(password()).unwrap();
    let first = write(&keys, &source().view(), None).unwrap();
    let (db, keys) = open(
        keys.vault,
        password(),
        catalog(),
        Limits::default(),
        None,
        &first,
    )
    .unwrap();
    let saved = db.view();
    edit(&db, "b1", "Tides");
    let pinned = db.view();
    edit(&db, "b2", "Later");
    let child = write(&keys, &pinned, Some((EVIDENCE, &saved, &first))).unwrap();
    let lines = |image: &Image| {
        wire::lines(&image.blobs[1])
            .map(Vec::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(first.blobs[0], child.blobs[0]);
    assert_ne!(lines(&first)[0], lines(&child)[0]);
    assert_eq!(lines(&first)[1], lines(&child)[1]);
    let (fresh, keys) = open(
        keys.vault,
        password(),
        catalog(),
        Limits::default(),
        Some(EVIDENCE),
        &child,
    )
    .unwrap();
    check(&fresh, &[book("b1", "Tides"), book("b2", "Waves")]);
    let before = fresh.view();
    fresh
        .apply(
            before.revision(),
            vec![
                Edit::delete("authors", "a1"),
                Edit::delete("books", "b1"),
                Edit::delete("books", "b2"),
            ],
        )
        .unwrap();
    let empty = write(&keys, &fresh.view(), Some(([8; 32], &before, &child))).unwrap();
    assert_eq!(empty.blobs.len(), 2);
    assert!(empty.blobs.iter().all(Vec::is_empty));
    let (again, _) = open(
        keys.vault,
        password(),
        catalog(),
        Limits::default(),
        Some([8; 32]),
        &empty,
    )
    .unwrap();
    assert!(
        again
            .collection("books")
            .unwrap()
            .get("b1")
            .unwrap()
            .is_none()
    );
}

#[test]
fn reject_invalid_input() {
    let mut image = vector(true);
    let load = |password, parent, image: &Image| {
        open(
            [1; 16],
            password,
            catalog(),
            Limits::default(),
            parent,
            image,
        )
    };
    assert!(matches!(
        load("wrong".into(), Some(EVIDENCE), &image),
        Err(UnlockFailed)
    ));
    assert!(matches!(load(password(), None, &image), Err(Damaged)));
    for invalid in [String::new(), "a".repeat(1025)] {
        assert!(matches!(
            load(invalid, Some(EVIDENCE), &image),
            Err(InvalidCredential)
        ));
    }
    assert!(matches!(
        load(password(), Some([8; 32]), &image),
        Err(Damaged)
    ));
    image.blobs[1] = vector(false).blobs.remove(1);
    assert!(matches!(
        load(password(), Some(EVIDENCE), &image),
        Err(Damaged)
    ));
}

#[test]
fn new_types_have_distinct_schema_bindings() {
    let binding = |field| {
        let db = Database::memory(
            DbSchema::new(1)
                .add_model(
                    Model::closed("items")
                        .primary_key("id", Type::Text)
                        .required("v", field),
                )
                .build()
                .unwrap(),
            vec![],
        )
        .unwrap();
        crate::serialization::binding(&db.0.snapshot())
    };
    let names = [Type::Text, Type::Boolean, Type::Date, Type::Decimal].map(binding);
    for (i, first) in names.iter().enumerate() {
        for second in &names[i + 1..] {
            assert_ne!(first, second);
        }
    }
}

fn scalar_catalog() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("flag", Type::Boolean)
                .required("date", Type::Date)
                .required("amount", Type::Decimal),
        )
        .build()
        .unwrap()
}

fn scalar_row() -> Document {
    json!({"id":"a","flag":true,"date":"2024-02-29","amount":"-12.50"})
}

#[test]
fn plain_reopen_scalars_and_reject_bad_date() {
    use crate::codec::plain::{self, SnapshotError};
    use sha2::{Digest, Sha256};

    let db = Database::memory(scalar_catalog(), vec![("items", scalar_row())]).unwrap();
    let files = plain::write(&db.view()).unwrap();
    let reopened = plain::open(scalar_catalog(), Limits::default(), &files).unwrap();
    assert_eq!(
        reopened.collection("items").unwrap().get("a").unwrap(),
        Some(scalar_row())
    );

    let mut invalid = files;
    let row = std::str::from_utf8(&invalid.blobs[0])
        .unwrap()
        .replace("2024-02-29", "2023-02-29");
    invalid.blobs[0] = row.into_bytes();
    let mut manifest: Document = serde_json::from_slice(&invalid.manifest).unwrap();
    manifest["files"][0]["sha256"] = json!(format!("{:x}", Sha256::digest(&invalid.blobs[0])));
    invalid.manifest = crate::serialization::encode(manifest);
    assert!(matches!(
        plain::open(scalar_catalog(), Limits::default(), &invalid),
        Err(SnapshotError::Validation(Error::Document))
    ));
}

#[test]
fn encrypted_reopen_scalars() {
    let db = Database::memory(scalar_catalog(), vec![("items", scalar_row())]).unwrap();
    let keys = Keys::new("scalar-test".into()).unwrap();
    let image = write(&keys, &db.view(), None).unwrap();
    let (fresh, _) = open(
        keys.vault,
        "scalar-test".into(),
        scalar_catalog(),
        Limits::default(),
        None,
        &image,
    )
    .unwrap();
    assert_eq!(
        fresh.collection("items").unwrap().get("a").unwrap(),
        Some(scalar_row())
    );
}

fn open_child(image: &Image) -> Result<(Database, Keys)> {
    open(
        [1; 16],
        password(),
        catalog(),
        Limits::default(),
        Some(EVIDENCE),
        image,
    )
}

#[test]
fn reject_changed_manifest_tag() {
    let mut image = vector(true);
    let mut manifest = framing::manifest(&image.manifest).unwrap();
    let tag = manifest.tag.as_mut().unwrap();
    tag.replace_range(..1, if tag.starts_with('A') { "B" } else { "A" });
    image.manifest = wire::line(&manifest);
    wire::inspect(&image, 3).unwrap();
    assert!(matches!(open_child(&image), Err(Damaged)));
}

#[test]
fn reject_misplaced_or_repeated_rows_under_a_valid_manifest() {
    let (_, keys) = open_child(&vector(true)).unwrap();
    let reject = |mut image: Image| {
        let mut m = framing::manifest(&image.manifest).unwrap();
        for ((_, hash), blob) in m.files.iter_mut().zip(&image.blobs) {
            *hash = wire::digest(blob);
        }
        m.sign(&keys.key).unwrap();
        image.manifest = wire::line(&m);
        wire::inspect(&image, 4)
            .unwrap()
            .verify(&keys.key, Some(EVIDENCE), &image)
            .unwrap();
        assert!(matches!(open_child(&image), Err(Damaged)));
    };
    let mut moved = vector(true);
    let original = std::mem::take(&mut moved.blobs[1]);
    let mut books = wire::lines(&original);
    let mut first: wire::Envelope = serde_json::from_slice(books.next().unwrap()).unwrap();
    first.0 = "b0".into();
    moved.blobs[1] = [wire::line(&first).as_slice(), books.next().unwrap()].concat();
    reject(moved);

    let mut swapped = vector(true);
    swapped.blobs.swap(0, 1);
    reject(swapped);

    let mut repeated = vector(true);
    repeated.blobs[0].extend_from_slice(AUTHORS);
    reject(repeated);
}
