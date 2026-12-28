use super::*;
use crate::{Document, Edit, Error, Model, Type};
use serde_json::json;

// The child fixture’s parent commit ID. The codec compares it as text.
const PARENT_ID: &str = "0707070707070707070707070707070707070707070707070707070707070707";
const OTHER_PARENT_ID: &str = "0808080808080808080808080808080808080808080808080808080808080808";
const AUTHORS: &[u8] = include_bytes!("tests/authors.jsonl");

fn password() -> Zeroizing<String> {
    Zeroizing::new("codec-fixture-only".into())
}

pub(crate) fn catalog() -> DbSchema {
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
        blobs: vec![AUTHORS.to_vec().into(), books.to_vec().into()],
    }
}

#[test]
fn golden() {
    for (child, title) in [(false, "Draft"), (true, "Tides")] {
        let image = vector(child);
        let parent = child.then_some(PARENT_ID);
        let (db, _) = open(password(), catalog(), Limits::default(), parent, &image).unwrap();
        check(&db, &[book("b1", title), book("b2", "Waves")]);
    }
}

#[test]
fn round_trip() {
    let keys = Keys::new(password()).unwrap();
    let first = write(&keys, &source().view(), None).unwrap();
    let (db, keys) = open(password(), catalog(), Limits::default(), None, &first).unwrap();
    let saved = db.view();
    edit(&db, "b1", "Tides");
    let pinned = db.view();
    edit(&db, "b2", "Later");
    let child = write(&keys, &pinned, Some((PARENT_ID, &saved, &first))).unwrap();
    let lines = |image: &Image| {
        wire::lines(&image.blobs[1])
            .map(Vec::from)
            .collect::<Vec<_>>()
    };
    assert!(std::sync::Arc::ptr_eq(&first.blobs[0], &child.blobs[0]));
    assert_eq!(
        framing::manifest(&first.manifest).unwrap().files[0],
        framing::manifest(&child.manifest).unwrap().files[0]
    );
    assert_ne!(lines(&first)[0], lines(&child)[0]);
    assert_eq!(lines(&first)[1], lines(&child)[1]);
    let (fresh, keys) = open(
        password(),
        catalog(),
        Limits::default(),
        Some(PARENT_ID),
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
    let empty = write(
        &keys,
        &fresh.view(),
        Some((OTHER_PARENT_ID, &before, &child)),
    )
    .unwrap();
    assert_eq!(empty.blobs.len(), 2);
    assert!(empty.blobs.iter().all(|b| b.is_empty()));
    let (again, _) = open(
        password(),
        catalog(),
        Limits::default(),
        Some(OTHER_PARENT_ID),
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
        open(password, catalog(), Limits::default(), parent, image)
    };
    assert!(matches!(
        load(Zeroizing::new("wrong".into()), Some(PARENT_ID), &image),
        Err(Password)
    ));
    assert!(matches!(load(password(), None, &image), Err(Damaged)));
    assert!(matches!(
        load(password(), Some(""), &vector(false)),
        Err(Damaged)
    ));
    assert!(matches!(
        load(password(), Some(PARENT_ID), &vector(false)),
        Err(Damaged)
    ));
    for invalid in [String::new(), "a".repeat(1025)] {
        assert!(matches!(
            load(Zeroizing::new(invalid), Some(PARENT_ID), &image),
            Err(Password)
        ));
    }
    assert!(matches!(
        load(password(), Some(OTHER_PARENT_ID), &image),
        Err(Damaged)
    ));
    image.blobs[1] = vector(false).blobs.remove(1);
    assert!(matches!(
        load(password(), Some(PARENT_ID), &image),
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
    use crate::codec::plain;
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
    invalid.blobs[0] = row.into_bytes().into();
    let mut manifest: Document = serde_json::from_slice(&invalid.manifest).unwrap();
    manifest["files"][0]["sha256"] =
        json!(format!("{:x}", Sha256::digest(invalid.blobs[0].as_slice())));
    invalid.manifest = crate::serialization::encode(manifest);
    assert!(matches!(
        plain::open(scalar_catalog(), Limits::default(), &invalid),
        Err(Schema(Error::Document))
    ));
}

#[test]
fn encrypted_reopen_scalars() {
    let db = Database::memory(scalar_catalog(), vec![("items", scalar_row())]).unwrap();
    let keys = Keys::new(Zeroizing::new("scalar-test".into())).unwrap();
    let image = write(&keys, &db.view(), None).unwrap();
    let (fresh, _) = open(
        Zeroizing::new("scalar-test".into()),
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
        password(),
        catalog(),
        Limits::default(),
        Some(PARENT_ID),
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
            .verify(&keys.key, Some(PARENT_ID), &image)
            .unwrap();
        assert!(matches!(open_child(&image), Err(Damaged)));
    };
    let mut moved = vector(true);
    let original = std::mem::take(&mut moved.blobs[1]);
    let mut books = wire::lines(&original);
    let mut first: wire::Envelope = serde_json::from_slice(books.next().unwrap()).unwrap();
    first.0 = "b0".into();
    moved.blobs[1] = [wire::line(&first).as_slice(), books.next().unwrap()]
        .concat()
        .into();
    reject(moved);

    let mut swapped = vector(true);
    swapped.blobs.swap(0, 1);
    reject(swapped);

    let mut repeated = vector(true);
    std::sync::Arc::make_mut(&mut repeated.blobs[0]).extend_from_slice(AUTHORS);
    reject(repeated);
}

pub(crate) fn damaged_images(mut check: impl FnMut(Files, crate::Options, VaultError)) {
    use crate::Options;
    let mut reject = |image: &Image, options, expected| {
        let mut files = Files::new();
        files.insert(HEADER.into(), Content::Bytes(image.manifest.clone()));
        for (name, data) in Layout::new(image.manifest.clone(), 3)
            .unwrap()
            .names
            .into_iter()
            .zip(&image.blobs)
        {
            files.insert(name, Content::Bytes(data.as_ref().clone()));
        }
        check(files, options, expected);
    };
    let mut image = vector(false);
    let (_, keys) = open(password(), catalog(), Limits::default(), None, &image).unwrap();
    let mut m = framing::manifest(&image.manifest).unwrap();
    let file = Arc::make_mut(&mut image.blobs[1]);
    let index = file.len() - 10;
    file[index] = if file[index] == b'A' { b'B' } else { b'A' };
    m.files[1].1 = wire::digest(file);
    m.sign(&keys.key).unwrap();
    image.manifest = wire::line(&m);
    wire::inspect(&image, 3)
        .unwrap()
        .verify(&keys.key, None, &image)
        .unwrap();
    reject(&image, Options::password(password().to_string()), Damaged);
    let mut plain = plain::write(&source().view()).unwrap();
    let data = Arc::make_mut(&mut plain.blobs[1]);
    let last = data.len() - 2;
    data[last] = b'!';
    let mut manifest: Document = serde_json::from_slice(&plain.manifest).unwrap();
    manifest["files"][1]["sha256"] = json!(wire::digest(data));
    plain.manifest = serialization::encode(manifest);
    reject(&plain, Options::plain(), Damaged);
    let data = Arc::make_mut(&mut plain.blobs[1]);
    data[last] = b'}';
    let i = data.windows(5).rposition(|w| w == b"title").unwrap();
    data[i] = b'x';
    let mut manifest: Document = serde_json::from_slice(&plain.manifest).unwrap();
    manifest["files"][1]["sha256"] = json!(wire::digest(data));
    plain.manifest = serialization::encode(manifest);
    reject(&plain, Options::plain(), Schema(Error::Document));
}
#[test]
fn future_format() {
    assert!(matches!(
        inventory(br#"{"format":3,"future":true}"#),
        Err(Unsupported)
    ));
}

#[test]
fn reuse_compares_with_the_supplied_parent() {
    let local = source();
    assert!(local.view().0.dirty.is_empty());
    let image = vector(true);
    let (parent, keys) = open_child(&image).unwrap();
    let files = encode(
        Some(&keys),
        &local.view(),
        Some(Parent {
            id: OTHER_PARENT_ID,
            view: &parent.view(),
            manifest: &image.manifest,
        }),
        |name, limit| {
            assert_eq!(name, "books.jsonl");
            assert!(image.blobs[1].len() <= limit);
            Ok(image.blobs[1].as_ref().clone())
        },
    )
    .unwrap();
    assert!(matches!(files["authors.jsonl"], Content::Unchanged));
    let Content::Bytes(books) = &files["books.jsonl"] else {
        panic!("different parent row reused")
    };
    let old: Vec<_> = wire::lines(&image.blobs[1]).collect();
    let new: Vec<_> = wire::lines(books).collect();
    assert_ne!(old[0], new[0]);
    assert_eq!(old[1], new[1]);
    let saved = materialize(files, Some(&image)).unwrap();
    let (fresh, _) = open(
        password(),
        catalog(),
        Limits::default(),
        Some(OTHER_PARENT_ID),
        &saved,
    )
    .unwrap();
    check(&fresh, &[book("b1", "Draft"), book("b2", "Waves")]);
}

#[test]
fn refuse_unlisted_file() {
    let image = vector(false);
    let layout = Layout::new(image.manifest.clone(), 3).unwrap();
    let mut files = layout
        .names
        .iter()
        .cloned()
        .zip(image.blobs.iter().map(|b| b.as_ref().clone()))
        .collect::<std::collections::BTreeMap<_, _>>();
    files.insert("extra".into(), vec![]);
    assert!(matches!(layout.image(files), Err(Damaged)));
}

pub(super) fn materialize(mut files: Files, previous: Option<&Image>) -> Result<Image> {
    let Some(Content::Bytes(manifest)) = files.remove(HEADER) else {
        return Err(Damaged);
    };
    let layout = Layout::new(manifest, 100_000)?;
    let mut blobs = Vec::new();
    for (i, name) in layout.names.iter().enumerate() {
        blobs.push(match files.remove(name).ok_or(Damaged)? {
            Content::Bytes(bytes) => bytes.into(),
            Content::Unchanged => previous.unwrap().blobs[i].clone(),
        });
    }
    require(files.is_empty())?;
    Ok(Image {
        manifest: layout.manifest,
        blobs,
    })
}

fn write(keys: &Keys, view: &View, previous: Option<(&str, &View, &Image)>) -> Result<Image> {
    let parent = previous.map(|(id, view, image)| Parent {
        id,
        view,
        manifest: &image.manifest,
    });
    let files = encode(Some(keys), view, parent, |name, _| {
        let image = previous.unwrap().2;
        let i = Layout::new(image.manifest.clone(), 100_000)?
            .names
            .iter()
            .position(|n| n == name)
            .unwrap();
        Ok(image.blobs[i].as_ref().clone())
    })?;
    materialize(files, previous.map(|p| p.2))
}
