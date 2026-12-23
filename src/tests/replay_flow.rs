//! Move books, undo, retry a filtered edit, then replay each batch prefix and keep editing.
//! This private test keeps the draft in memory only. Losing the image loses the draft.
use crate::{
    Database, DbSchema, Document, Edit, Error, Limits, Model, Type, View,
    replay::{Delta, Draft, Image},
};
use serde_json::json;

const COMMITTED: u64 = 7;

fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("authors")
                .primary_key("key", Type::Text)
                .required("name", Type::Text),
        )
        .add_model(
            Model::closed("books")
                .primary_key("code", Type::Text)
                .required_reference("author", "authors")
                .index("author"),
        )
        .build()
        .unwrap()
}

fn ada() -> Document {
    json!({"key":"a1","name":"Ada"})
}
fn dev() -> Document {
    json!({"key":"a2","name":"Dev"})
}
fn book(code: &str, author: &str) -> Document {
    json!({"code":code,"author":author})
}

fn rows() -> Vec<(&'static str, Document)> {
    vec![
        ("books", book("b3", "a2")),
        ("books", book("b2", "a1")),
        ("books", book("b10", "a1")),
        ("authors", dev()),
        ("authors", ada()),
    ]
}

fn move_books() -> Vec<Edit> {
    vec![
        Edit::delete("authors", "a1"),
        Edit::replace("books", "b2", book("b2", "a2")),
        Edit::replace("books", "b10", book("b10", "a2")),
    ]
}

fn undo() -> Vec<Edit> {
    vec![
        Edit::replace("books", "b2", book("b2", "a1")),
        Edit::replace("books", "b10", book("b10", "a1")),
        Edit::put("authors", ada()),
    ]
}

#[derive(Clone, Copy)]
enum Catalog {
    Original,
    Moved,
    Filtered,
}
use Catalog::*;

impl Catalog {
    fn check(self, view: &View) {
        let authors = view.collection("authors").unwrap();
        let books = view.collection("books").unwrap();
        let index = |id| books.find().where_eq("author", id).collect().unwrap();
        let (ada_row, owner, by_ada, by_dev, dirty) = match self {
            Original => (
                Some(ada()),
                "a1",
                vec![book("b10", "a1"), book("b2", "a1")],
                vec![book("b3", "a2")],
                vec![],
            ),
            Moved | Filtered => {
                let mut keys = vec![("books", "b10"), ("books", "b2")];
                if matches!(self, Moved) {
                    keys.push(("authors", "a1"));
                }
                (
                    matches!(self, Filtered).then(ada),
                    "a2",
                    vec![],
                    vec![book("b10", "a2"), book("b2", "a2"), book("b3", "a2")],
                    keys,
                )
            }
        };
        assert!(authors.get("a1").unwrap() == ada_row);
        assert!(authors.get("a2").unwrap() == Some(dev()));
        for code in ["b10", "b2"] {
            assert!(books.get(code).unwrap() == Some(book(code, owner)));
        }
        assert!(books.get("b3").unwrap() == Some(book("b3", "a2")));
        assert!(index("a1") == by_ada);
        assert!(index("a2") == by_dev);
        let mut keys = view.dirty_keys();
        keys.sort();
        let mut expected: Vec<_> = dirty
            .into_iter()
            .map(|(c, id)| (String::from(c), String::from(id)))
            .collect();
        expected.sort();
        assert!(keys == expected);
    }

    fn check_draft(self, draft: &Draft) {
        self.check(&draft.view());
        let mut delta = vec![];
        if matches!(self, Moved) {
            delta.push(Delta::Delete("authors".into(), "a1".into()));
        }
        if !matches!(self, Original) {
            delta.push(Delta::Put("books".into(), book("b10", "a2")));
            delta.push(Delta::Put("books".into(), book("b2", "a2")));
        }
        assert!(draft.delta() == delta);
    }
}

fn replay(image: &Image) -> Draft {
    Draft::replay(schema(), COMMITTED, Limits::default(), image).unwrap()
}

fn prefix(draft: &Draft, db: &Database, expected: Catalog, count: usize, bytes: usize) -> Image {
    expected.check(&db.view());
    expected.check_draft(draft);
    let image = draft.freeze();
    assert_eq!((image.len(), image.bytes()), (count, bytes));
    image
}

fn check_replay(image: &Image, expected: Catalog) -> Draft {
    // A lower selection limit constrains reads without rerunning the filter.
    let limited =
        Draft::replay(schema(), COMMITTED, Limits::default().max_matches(1), image).unwrap();
    let owner = if matches!(expected, Original) {
        "a1"
    } else {
        "a2"
    };
    let matches = limited
        .view()
        .collection("books")
        .unwrap()
        .find()
        .where_eq("author", owner);
    assert!(matches!(matches.collect(), Err(Error::LimitExceeded)));

    let restored = replay(image);
    expected.check_draft(&restored);
    assert!(restored.freeze() == *image);
    let rev = restored.view().revision();
    assert_eq!(
        restored
            .apply(rev.clone(), vec![Edit::delete("authors", "a2")])
            .unwrap_err(),
        Error::Reference
    );
    assert_eq!(restored.view().revision(), rev);
    assert!(restored.freeze() == *image);
    restored
}

fn load() -> Draft {
    Draft::memory(schema(), COMMITTED, rows(), Limits::default()).unwrap()
}

#[test]
fn held_views_keep_their_own_records_and_indexes() {
    let draft = load();
    let original = draft.view();
    draft.apply(original.revision(), move_books()).unwrap();
    let moved = draft.view();
    draft.apply(moved.revision(), undo()).unwrap();
    drop(draft);
    Original.check(&original);
    Moved.check(&moved);
}

#[test]
fn replay_every_prefix_then_continue_editing() {
    let db = Database::memory(schema(), rows()).unwrap();
    let draft = load();
    let zero = prefix(&draft, &db, Original, 0, 0);
    let base = draft.view().revision();
    let mut incomplete = move_books();
    incomplete.pop();
    assert_eq!(
        draft.apply(base.clone(), incomplete).unwrap_err(),
        Error::Reference
    );
    assert_eq!(draft.view().revision(), base);
    assert!(draft.freeze() == zero);
    Original.check_draft(&draft);

    let moved = draft.apply(base.clone(), move_books()).unwrap();
    assert_ne!(moved.revision, base);
    assert_eq!(moved.changed, 3);
    assert_eq!(
        db.apply(db.view().revision(), move_books())
            .unwrap()
            .changed,
        3
    );
    // 16 header + 18 delete + two book puts (42 and 41).
    let one = prefix(&draft, &db, Moved, 1, 117);
    let undone = draft.apply(moved.revision.clone(), undo()).unwrap();
    assert_ne!(undone.revision, moved.revision);
    assert_ne!(undone.revision, base);
    assert_eq!(undone.changed, 3);
    db.apply(db.view().revision(), undo()).unwrap();
    // Restoring Ada costs 41 bytes instead of the 18-byte delete.
    let two = prefix(&draft, &db, Original, 2, 257);
    let rev = undone.revision;
    let noop = draft
        .apply(rev.clone(), vec![Edit::put("authors", ada())])
        .unwrap();
    assert_eq!(noop.changed, 0);
    assert_eq!(noop.revision, rev);
    assert!(draft.freeze() == two);

    let mut calls: usize = 0;
    for reject in [true, false] {
        let result = draft.update_many(rev.clone(), "books", "author", "a1", |doc| {
            calls += 1;
            let last = calls.is_multiple_of(2);
            assert!(doc["code"] == if last { "b2" } else { "b10" });
            if last {
                Original.check_draft(&draft);
                assert!(draft.freeze() == two);
                assert_eq!(draft.apply(rev.clone(), vec![]).unwrap_err(), Error::Busy);
                if reject {
                    return Err(Error::Callback("stop"));
                }
            }
            doc["author"] = json!("a2");
            Ok(())
        });
        if reject {
            assert_eq!(result.unwrap_err(), Error::Callback("stop"));
            assert_eq!(calls, 2);
            assert_eq!(draft.view().revision(), rev);
            assert!(draft.freeze() == two);
            Original.check_draft(&draft);
        } else {
            let outcome = result.unwrap();
            assert_eq!(outcome.changed, 2);
            assert_ne!(outcome.revision, rev);
            assert_eq!(draft.view().revision(), outcome.revision);
        }
    }
    assert_eq!(calls, 4);
    let direct = db
        .collection("books")
        .unwrap()
        .find()
        .where_eq("author", "a1")
        .update_many(|doc| {
            doc["author"] = json!("a2");
            Ok(())
        })
        .unwrap();
    assert_eq!(direct.changed, 2);
    let three = prefix(&draft, &db, Filtered, 3, 356);
    let old = draft.view().revision();
    drop(draft);

    // Reopen earlier images only after all later appends.
    let empty = check_replay(&zero, Original);
    assert_eq!(empty.apply(base, move_books()).unwrap_err(), Error::Stale);
    check_replay(&one, Moved);
    check_replay(&two, Original);
    let narrow = Limits::default().max_rows(4);
    assert!(matches!(
        Draft::replay(schema(), COMMITTED, narrow, &one),
        Err(Error::LimitExceeded)
    ));
    check_replay(&one, Moved);
    let restored = check_replay(&three, Filtered);
    assert_eq!(calls, 4);
    let delete = || vec![Edit::delete("authors", "a1")];
    let current = restored.view().revision();
    assert_eq!(restored.apply(old, delete()).unwrap_err(), Error::Stale);
    assert!(restored.freeze() == three);
    let next = restored.apply(current.clone(), delete()).unwrap();
    assert_eq!(next.changed, 1);
    assert_ne!(next.revision, current);
    assert_eq!(db.apply(db.view().revision(), delete()).unwrap().changed, 1);
    let four = prefix(&restored, &db, Moved, 4, 390);
    drop(restored);
    check_replay(&four, Moved);
    assert_eq!(calls, 4);
}
