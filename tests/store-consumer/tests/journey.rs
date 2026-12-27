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
    store::{Client, ClientError, Head, Prepared, Store, VerifiedBase, VerifiedResolution},
};
use std::cell::{Cell, OnceCell};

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
    expect_stock(view, moved, 0);
}

pub(super) fn expect_stock(view: &View, moved: bool, stock: i64) {
    let authors = view.collection("authors").unwrap();
    let ada = json!({"id":"a1","name":"Ada"});
    assert!(authors.get("a1").unwrap() == (!moved).then_some(ada));
    assert!(authors.get("a2").unwrap() == Some(json!({"id":"a2","name":"Dev"})));
    let books = view.collection("books").unwrap();
    let (owner, empty) = if moved { ("a2", "a1") } else { ("a1", "a2") };
    let expected = [
        json!({"id":"b1","authorId":owner,"title":"Tides","genre":"Thriller","stock":3,"edition":{"year":2024,"languages":["en","fr"]}}),
        json!({"id":"b2","authorId":owner,"title":"Wind","genre":"Thriller","stock":stock,"edition":{"year":2025,"languages":["en"]}}),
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

pub(super) fn linked(moved: bool) -> Vec<Edit> {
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

fn client() -> Client {
    Client::new(password()).unwrap()
}

// Only the pinned submission and independently retained evidence survive reply loss.
pub(super) fn save_change<S: Store>(
    client: &Client,
    store: &S,
    base: &VerifiedBase,
    submitted: &View,
    approve: impl Fn(&str, &str) -> bool,
) -> Head {
    match client
        .prepare(store, base, submitted.revision(), submitted, approve)
        .unwrap()
    {
        Prepared::NoChange(_) => panic!("expected a changed submission"),
        Prepared::Change { plan, receipt } => {
            let target = receipt.target();
            let mut retained = client
                .retain_attempt(store, receipt, base, submitted)
                .unwrap();
            retained.mark_dispatch_possible().unwrap();
            drop(client.publish(store, plan, &mut retained));
            let result = client
                .resolve_and_verify(store, &mut retained, schema(), Limits::default())
                .unwrap();
            assert!(matches!(result, VerifiedResolution::Confirmed));
            let head = retained.promote_submitted_once().unwrap();
            assert!(head == target);
            assert!(retained.promote_submitted_once().is_err());
            head
        }
    }
}

pub(super) fn run<S: Store>(store: &S) -> [View; 3] {
    let writer = client();
    let initial = Database::memory(schema(), rows().into()).unwrap();
    let genesis = initial.view();
    expect(&genesis, false);
    let absence = writer.trusted_absence(store).unwrap();
    let a = save_change(&writer, store, &absence, &genesis, approve);

    let load = |who: &Client, head| who.open(store, head, schema(), Limits::default()).unwrap();
    let (db, base) = load(&writer, &a);
    let original = db.view();
    expect(&original, false);
    assert!(original.dirty_keys().is_empty());
    let unchanged = |view: &View| {
        let prepared = writer
            .prepare(store, &base, view.revision(), view, |_, _| {
                panic!("unexpected approval")
            })
            .unwrap();
        match prepared {
            Prepared::NoChange(verified) => {
                expect(&verified, false);
                assert!(verified.dirty_keys().is_empty());
            }
            Prepared::Change { .. } => panic!("unexpected write"),
        }
    };
    unchanged(&original);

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
    unchanged(&undone);

    let competitor = client();
    let observer = client();
    let (loser, other) = load(&competitor, &a);
    let (idle, idle_base) = load(&observer, &a);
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
    let Prepared::Change {
        plan: competing,
        receipt,
    } = competitor
        .prepare(store, &other, edit.revision, &competing_view, approve)
        .unwrap()
    else {
        panic!("expected competing change")
    };
    let losing_target = receipt.target();
    let mut losing = competitor
        .retain_attempt(store, receipt, &other, &competing_view)
        .unwrap();

    let submitted = change(&db, true);
    // Preparing an older pin intentionally submits that snapshot alone.
    unchanged(&undone);
    assert!(db.view().revision() == submitted.revision());
    assert_eq!(db.view().dirty_keys().len(), 3);
    expect(&db.view(), true);

    let asked = Cell::new(false);
    let track_approval = |_: &str, _: &str| {
        asked.set(true);
        true
    };
    assert!(matches!(
        writer.prepare(store, &base, undone.revision(), &submitted, track_approval),
        Err(ClientError::Stale)
    ));
    // Another open of the same head has its own database identity.
    let (foreign, _) = load(&writer, &a);
    let clean = foreign.view();
    expect(&clean, false);
    let moved = change(&foreign, true);
    for pin in [&clean, &moved] {
        assert!(matches!(
            writer.prepare(store, &base, pin.revision(), pin, track_approval),
            Err(ClientError::Binding)
        ));
    }
    assert!(!asked.get());

    // Equal records from this database still belong to different revisions.
    expect(&earlier_move, true);
    assert!(earlier_move.revision() != submitted.revision());
    let reject_before_dispatch = |wrong: &View| {
        let Prepared::Change {
            plan: _plan,
            receipt,
        } = writer
            .prepare(store, &base, submitted.revision(), &submitted, approve)
            .unwrap()
        else {
            panic!("expected linked change")
        };
        // Binding must fail before there is an attempt to mark for dispatch.
        assert!(matches!(
            writer.retain_attempt(store, receipt, &base, wrong),
            Err(ClientError::Binding)
        ));
    };
    for wrong in [&earlier_move, &undone] {
        reject_before_dispatch(wrong);
        let (reopened, _) = load(&client(), &a);
        let verified = reopened.view();
        expect(&verified, false);
        assert!(verified.dirty_keys().is_empty());
    }

    let reversed = OnceCell::new();
    let b = save_change(&writer, store, &base, &submitted, |c, id| {
        reversed.get_or_init(|| change(&db, false));
        approve(c, id)
    });
    let later = reversed.into_inner().expect("expected approval");
    assert!(db.view().revision() == later.revision());
    expect(&later, false);
    expect(&submitted, true);
    assert!(b.vault_id() == a.vault_id() && b.fingerprint() != a.fingerprint());
    losing.mark_dispatch_possible().unwrap();
    assert!(matches!(
        competitor.publish(store, competing, &mut losing),
        Err(ClientError::Conflict)
    ));
    assert!(losing_target != b);
    assert!(loser.collection("books").unwrap().get("b1").unwrap() == Some(book));
    let idle_view = idle.view();
    assert!(matches!(
        observer.prepare(store, &idle_base, idle_view.revision(), &idle_view, approve),
        Err(ClientError::Conflict)
    ));
    assert!(matches!(
        writer.open(store, &a, schema(), Limits::default()),
        Err(ClientError::Conflict)
    ));
    expect(&original, false);
    expect(&db.view(), false);
    assert!(later.revision() == db.view().revision());

    let (saved, saved_base) = load(&writer, &b);
    let committed = saved.view();
    expect(&committed, true);
    assert!(saved.view().dirty_keys().is_empty());
    // Reapply the reviewed inverse only after checking the exact committed B.
    let inverse = change(&saved, false);
    let c = save_change(&writer, store, &saved_base, &inverse, approve);
    assert!(
        c.vault_id() == a.vault_id()
            && c.fingerprint() != a.fingerprint()
            && c.fingerprint() != b.fingerprint()
    );
    for prior in [&a, &b] {
        assert!(matches!(
            writer.open(store, prior, schema(), Limits::default()),
            Err(ClientError::Conflict)
        ));
    }
    let (restored, _) = load(&writer, &c);
    expect(&restored.view(), false);
    assert!(restored.view().dirty_keys().is_empty());
    [original, committed, restored.view()]
}
