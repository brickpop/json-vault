//! Pin a dirty catalog, edit the source, then export and reopen the pinned bytes.
//! Reject malformed input, re-export the clean copy and continue editing.
//! Synthetic plaintext stays in memory. The hashes provide no authentication.

const AUTHORS: &[u8] = b"{\"id\":\"a1\",\"name\":\"Ada\"}\n";
const BOOKS: &[u8] = b"{\"authorId\":\"a1\",\"id\":\"b1\",\"title\":\"Tides\"}\n";
const BOOK_HASH: &str = "579d8572d8dad2097616a32e4b1f7080ced4195d726ff97561ea040939cd6956";
const MANIFEST: &str = concat!(
    r#"{"binding":"ab33af7b87f926ce5c74db45ec23158057e6c7770da894dd5427b45b688ac0a0","files":["#,
    r#"{"bytes":25,"collection":"authors","rows":1,"sha256":"#,
    r#""02c9a3e3c7a2ebd0eec722884eb758e2aeed6ee0708406d24e66c947de33e337"},"#,
    r#"{"bytes":44,"collection":"books","rows":1,"sha256":"#,
    r#""579d8572d8dad2097616a32e4b1f7080ced4195d726ff97561ea040939cd6956"}],"#,
    r#""format":1,"mode":"plain","schema":1}"#,
);

use crate::{
    Database, DbSchema, Document, Edit, Error, Limits, Model, Type, View,
    plain::{self, Files, Part, SnapshotError, Stage},
};
use serde_json::json;
use std::io::Read;

struct MemoryFiles {
    manifest: Vec<u8>,
    blobs: Vec<Vec<u8>>,
}

impl Files for MemoryFiles {
    fn count(&self) -> Result<usize, SnapshotError> {
        Ok(self.blobs.len())
    }
    fn reader(&self, part: Part) -> Result<impl Read + '_, SnapshotError> {
        let bytes = match part {
            Part::Manifest => &self.manifest,
            Part::Collection(slot) => self
                .blobs
                .get(usize::from(slot))
                .ok_or(SnapshotError::Source)?,
        };
        Ok(bytes.as_slice())
    }
}

struct MemoryStage {
    blobs: Vec<Vec<u8>>,
    current: Option<Vec<u8>>,
}

impl MemoryStage {
    fn new() -> Self {
        Self {
            blobs: vec![],
            current: None,
        }
    }
}

impl Stage for MemoryStage {
    type Files = MemoryFiles;
    fn begin(&mut self, slot: u16) -> Result<(), SnapshotError> {
        assert!(self.current.is_none());
        assert_eq!(usize::from(slot), self.blobs.len());
        self.current = Some(vec![]);
        Ok(())
    }
    fn push(&mut self, bytes: &[u8]) -> Result<(), SnapshotError> {
        self.current
            .as_mut()
            .expect("begin before push")
            .extend_from_slice(bytes);
        Ok(())
    }
    fn end(&mut self) -> Result<(), SnapshotError> {
        self.blobs
            .push(self.current.take().expect("begin before end"));
        Ok(())
    }
    fn finish(self, manifest: Vec<u8>) -> Result<MemoryFiles, SnapshotError> {
        assert!(self.current.is_none());
        Ok(MemoryFiles {
            manifest,
            blobs: self.blobs,
        })
    }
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

fn book(title: &str) -> Document {
    json!({"title":title,"id":"b1","authorId":"a1"})
}

fn check(view: &View, title: &str) {
    let authors = view.collection("authors").unwrap();
    let books = view.collection("books").unwrap();
    assert!(authors.get("a1").unwrap() == Some(json!({"id":"a1","name":"Ada"})));
    assert!(books.get("b1").unwrap() == Some(book(title)));
    assert!(books.find().where_eq("authorId", "a1").collect().unwrap() == [book(title)]);
}

fn export(view: &View) -> MemoryFiles {
    let files = plain::write(view, MemoryStage::new()).unwrap();
    assert!(files.manifest == MANIFEST.as_bytes());
    assert_eq!(files.blobs.len(), 2);
    assert!(files.blobs[0] == AUTHORS);
    assert!(files.blobs[1] == BOOKS);
    files
}

#[test]
fn reopen_pinned_bytes_then_edit_and_delete() {
    let (files, old) = {
        let db = Database::memory(
            catalog(),
            vec![
                ("books", book("Draft")),
                ("authors", json!({"name":"Ada","id":"a1"})),
            ],
        )
        .unwrap();
        db.apply(
            db.view().revision(),
            vec![Edit::put("books", book("Tides"))],
        )
        .unwrap();
        let pinned = db.view();
        let later = db
            .apply(pinned.revision(), vec![Edit::put("books", book("Waves"))])
            .unwrap();
        let files = export(&pinned);
        check(&pinned, "Tides");
        let live = db.view();
        check(&live, "Waves");
        assert_eq!(live.revision(), later.revision);
        for view in [&pinned, &live] {
            assert!(view.dirty_keys() == [("books".into(), "b1".into())]);
        }
        (files, pinned.revision())
    };

    // Replace the final closing brace with ! and update only the digest.
    let mut blobs = files.blobs.clone();
    blobs[1][BOOKS.len() - 2] = b'!';
    let damaged = MemoryFiles {
        manifest: MANIFEST
            .replace(
                BOOK_HASH,
                "04b65753a27976b6b5c396f37d6da3a5e3fe089e876e482d4bac6c59e24fc250",
            )
            .into_bytes(),
        blobs,
    };
    assert!(matches!(
        plain::open(catalog(), Limits::default(), &damaged),
        Err(SnapshotError::Malformed)
    ));

    let fresh = plain::open(catalog(), Limits::default(), &files).unwrap();
    let clean = fresh.view();
    check(&clean, "Tides");
    assert!(clean.dirty_keys().is_empty());
    assert_ne!(clean.revision(), old);
    export(&clean);

    let edit = || vec![Edit::replace("books", "b1", book("Current"))];
    assert_eq!(fresh.apply(old, edit()).unwrap_err(), Error::Stale);
    assert_eq!(
        fresh
            .apply(clean.revision(), vec![Edit::delete("authors", "a1")])
            .unwrap_err(),
        Error::Reference
    );
    assert_eq!(fresh.view().revision(), clean.revision());
    assert!(fresh.view().dirty_keys().is_empty());
    let changed = fresh.apply(clean.revision(), edit()).unwrap();
    assert_eq!(changed.changed, 1);
    check(&fresh.view(), "Current");
    let removed = fresh
        .apply(
            changed.revision,
            vec![Edit::delete("authors", "a1"), Edit::delete("books", "b1")],
        )
        .unwrap();
    assert_eq!(removed.changed, 2);
    let empty = fresh.view();
    assert!(
        empty
            .collection("authors")
            .unwrap()
            .get("a1")
            .unwrap()
            .is_none()
    );
    let books = empty.collection("books").unwrap();
    assert!(books.get("b1").unwrap().is_none());
    assert!(
        books
            .find()
            .where_eq("authorId", "a1")
            .collect()
            .unwrap()
            .is_empty()
    );
    check(&clean, "Tides");
}
