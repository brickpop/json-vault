//! Application assertions shared by both destinations. No fault controls.
use super::{
    common::{catalog, rows},
    json_vault,
};
use json_vault::{Database, DbSchema, Edit, View};
use serde_json::json;
use std::collections::BTreeSet;

use json_vault::{
    Limits,
    store::{Error, PublishError, Publisher, Resolution, Store, create, open, resolve},
};
use std::cell::Cell;

pub(super) fn schema() -> DbSchema {
    catalog().unwrap()
}
pub(super) fn password() -> String {
    "synthetic-store-only".into()
}
pub(super) fn approve(collection: &str, id: &str) -> bool {
    matches!(
        (collection, id),
        ("authors", "a1" | "a2") | ("books", "b1" | "b2")
    )
}

// Keep expectations independent of both input construction and the saved package.
pub(super) fn expect(view: &View, moved: bool) {
    let authors = view.collection("authors").unwrap();
    let ada = json!({"id":"a1","name":"Ada"});
    assert!(authors.get("a1").unwrap() == (!moved).then_some(ada));
    assert!(authors.get("a2").unwrap() == Some(json!({"id":"a2","name":"Dev"})));
    let books = view.collection("books").unwrap();
    let (owner, empty) = if moved { ("a2", "a1") } else { ("a1", "a2") };
    let expected = [
        json!({"id":"b1","authorId":owner,"title":"Tides","genre":"Thriller","stock":3,"edition":{"year":2024,"languages":["en","fr"]}}),
        json!({"id":"b2","authorId":owner,"title":"Wind","genre":"Thriller","stock":0,"edition":{"year":2025,"languages":["en"]}}),
    ];
    for (id, doc) in ["b1", "b2"].into_iter().zip(&expected) {
        assert!(books.get(id).unwrap().as_ref() == Some(doc));
    }
    let by_author = |id: &str| books.find().where_eq("authorId", id).collect().unwrap();
    assert!(by_author(owner) == expected);
    assert!(by_author(empty).is_empty());
    assert!(
        books
            .find()
            .where_eq("genre", "Thriller")
            .collect()
            .unwrap()
            == expected
    );
}

fn linked(moved: bool) -> Vec<Edit> {
    let [(_, mut one), (_, mut two), (_, ada), _] = rows();
    let author = if moved {
        one["authorId"] = json!("a2");
        two["authorId"] = json!("a2");
        Edit::delete("authors", "a1")
    } else {
        Edit::put("authors", ada)
    };
    vec![
        author,
        Edit::replace("books", "b2", two),
        Edit::replace("books", "b1", one),
    ]
}

pub(super) fn change(db: &Database, moved: bool) -> View {
    let revision = db.view().revision();
    let outcome = db.apply(revision.clone(), linked(moved)).unwrap();
    let view = db.view();
    assert!(
        outcome.changed == 3 && outcome.revision != revision && view.revision() == outcome.revision
    );
    expect(&view, moved);
    if moved {
        let keys = view.dirty_keys();
        assert_eq!(keys.len(), 3);
        assert!(
            keys.iter()
                .map(|(c, id)| (c.as_str(), id.as_str()))
                .collect::<BTreeSet<_>>()
                == BTreeSet::from([("authors", "a1"), ("books", "b1"), ("books", "b2")])
        );
    }
    view
}

pub(super) fn run<S: Store>(store: &S) -> [View; 3] {
    let initial = Database::memory(schema(), rows().into()).unwrap();
    let genesis = initial.view();
    expect(&genesis, false);
    let create = create(store, &genesis, password(), approve).unwrap();
    let vault = create.vault_id();
    create
        .check_submission(store, vault, &schema(), None, &genesis)
        .unwrap();
    let receipt = create.receipt();
    let a = create.publish().unwrap();
    assert!(a == receipt.target());

    let load = |head| open(store, head, password(), schema(), Limits::default()).unwrap();
    let (db, base) = load(&a);
    let original = db.view();
    expect(&original, false);
    assert!(original.dirty_keys().is_empty());
    assert!(
        base.prepare_save(original.revision(), |_, _| panic!("clean save"))
            .unwrap()
            .is_none()
    );

    let mut incomplete = linked(true);
    incomplete.remove(1); // Leave b2 pointing to the deleted author.
    assert!(matches!(
        db.apply(original.revision(), incomplete),
        Err(json_vault::Error::Reference)
    ));
    assert!(db.view().revision() == original.revision() && db.view().dirty_keys().is_empty());
    expect(&db.view(), false);
    let earlier_move = change(&db, true);
    let undone = change(&db, false);
    assert!(
        base.prepare_save(undone.revision(), |_, _| panic!("inverse save"))
            .unwrap()
            .is_none()
    );

    let (loser, other) = load(&a);
    let (idle, idle_base) = load(&a);
    let mut book = rows()[0].1.clone();
    book["stock"] = json!(9);
    let edit = loser
        .apply(
            loser.view().revision(),
            vec![Edit::replace("books", "b1", book.clone())],
        )
        .unwrap();
    let competing_view = loser.view();
    assert!(competing_view.revision() == edit.revision);
    let competing = other.prepare_save(edit.revision, approve).unwrap().unwrap();
    competing
        .check_submission(store, vault, &schema(), Some(&a), &competing_view)
        .unwrap();
    let losing_receipt = competing.receipt();

    let submitted = change(&db, true);
    assert!(matches!(
        base.prepare_save(undone.revision(), approve),
        Err(Error::Stale)
    ));
    let reversed = Cell::new(false);
    let plan = base
        .prepare_save(submitted.revision(), |c, id| {
            if !reversed.replace(true) {
                change(&db, false);
            }
            approve(c, id)
        })
        .unwrap()
        .unwrap();
    assert!(reversed.get());
    let later = db.view();
    expect(&later, false);
    expect(&submitted, true);
    assert!(
        plan.check_submission(store, vault, &schema(), Some(&a), &later)
            .is_err()
    );
    // Same database and identical rows, but a different submitted revision.
    expect(&earlier_move, true);
    assert!(earlier_move.revision() != submitted.revision());
    assert!(
        plan.check_submission(store, vault, &schema(), Some(&a), &earlier_move)
            .is_err()
    );
    plan.check_submission(store, vault, &schema(), Some(&a), &submitted)
        .unwrap();
    let pending = plan.receipt();
    let expected = pending.target();
    // Simulate a lost successful reply. Only the retained record can settle it.
    assert!(plan.publish().is_ok());
    let Resolution::Confirmed(b) = resolve(
        store,
        &pending,
        password(),
        schema(),
        Limits::default(),
        Publisher::Stopped,
    )
    .unwrap() else {
        panic!("unresolved save")
    };
    assert!(b == expected && b.fingerprint() != a.fingerprint());
    assert!(matches!(
        competing.publish(),
        Err(PublishError::Rejected(Error::Conflict))
    ));
    assert!(losing_receipt.target() != b);
    assert!(loser.collection("books").unwrap().get("b1").unwrap() == Some(book));
    assert!(matches!(
        idle_base.prepare_save(idle.view().revision(), approve),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        open(store, &a, password(), schema(), Limits::default()),
        Err(Error::Conflict)
    ));
    expect(&original, false);
    expect(&db.view(), false);
    assert!(later.revision() == db.view().revision());

    let (saved, saved_base) = load(&b);
    let committed = saved.view();
    expect(&committed, true);
    assert!(saved.view().dirty_keys().is_empty());
    // Reapply the reviewed inverse only after checking the exact committed B.
    let inverse = change(&saved, false);
    let plan = saved_base
        .prepare_save(inverse.revision(), approve)
        .unwrap()
        .unwrap();
    plan.check_submission(store, vault, &schema(), Some(&b), &inverse)
        .unwrap();
    let receipt = plan.receipt();
    let c = plan.publish().unwrap();
    assert!(
        c == receipt.target()
            && c.fingerprint() != a.fingerprint()
            && c.fingerprint() != b.fingerprint()
    );
    for prior in [&a, &b] {
        assert!(matches!(
            open(store, prior, password(), schema(), Limits::default()),
            Err(Error::Conflict)
        ));
    }
    let (restored, _) = load(&c);
    expect(&restored.view(), false);
    assert!(restored.view().dirty_keys().is_empty());
    [original, committed, restored.view()]
}
