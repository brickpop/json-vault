//! The memory destination lasts only as long as its Session.
mod common;
#[path = "support/passed.rs"]
mod passed;

use json_vault::{
    Edit, Error, Limits, Protection, Query, Revision, SaveId,
    SaveState::{self, Idle, Pending, Prepared},
    Session,
    SessionError::{Binding, Busy, Core},
    Settlement::Confirmed,
    View,
};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Catalog {
    Original,
    Moved,
    Restocked,
    Both,
}
use Catalog::{Both, Moved, Original, Restocked};
type Keys = &'static [(&'static str, &'static str)];
const MOVE: Keys = &[("authors", "a1"), ("books", "b1"), ("books", "b2")];
const SECOND: Keys = &[("books", "b2")];

fn memory() -> Session {
    Session::memory(
        common::catalog().unwrap(),
        common::rows().into(),
        Limits::default(),
    )
    .unwrap()
}

fn check(view: &View, catalog: Catalog, dirty: Keys) {
    let authors = view.collection("authors").unwrap();
    let original = catalog == Original;
    assert!(authors.get("a1").unwrap() == original.then(|| json!({"id":"a1","name":"Ada"})));
    assert!(authors.get("a2").unwrap() == Some(json!({"id":"a2","name":"Dev"})));
    let (owner, empty) = if original { ("a1", "a2") } else { ("a2", "a1") };
    let first = if catalog == Both { 7 } else { 3 };
    let second = if matches!(catalog, Restocked | Both) {
        7
    } else {
        0
    };
    let expected = [
        json!({"id":"b1","authorId":owner,"title":"Tides","genre":"Thriller","stock":first,"edition":{"year":2024,"languages":["en","fr"]}}),
        json!({"id":"b2","authorId":owner,"title":"Wind","genre":"Thriller","stock":second,"edition":{"year":2025,"languages":["en"]}}),
    ];
    let books = view.collection("books").unwrap();
    for (id, row) in ["b1", "b2"].into_iter().zip(&expected) {
        assert!(books.get(id).unwrap().as_ref() == Some(row));
    }
    let find = |field: &str, value: &str| books.find().where_eq(field, value).collect().unwrap();
    assert!(find("authorId", owner) == expected);
    assert!(find("authorId", empty).is_empty());
    assert!(find("genre", "Thriller") == expected);
    let keys = view.dirty_keys();
    assert_eq!(keys.len(), dirty.len());
    assert!(
        keys.iter()
            .map(|(c, id)| (c.as_str(), id.as_str()))
            .collect::<BTreeSet<_>>()
            == dirty.iter().copied().collect()
    );
}

fn state(
    s: &Session,
    saved: Catalog,
    live: Catalog,
    dirty: Keys,
    phase: SaveState,
    last: Option<&SaveId>,
) {
    check(&s.saved(), saved, &[]);
    check(&s.view(), live, dirty);
    let status = s.status();
    assert_eq!(status.dirty, !dirty.is_empty());
    assert_eq!(status.protection, Protection::MemoryOnly);
    assert_eq!(status.save, phase);
    assert_eq!(status.last.as_ref(), last);
}

fn edit(s: &mut Session, to: Catalog) {
    let [(_, mut one), (_, mut two), (_, ada), _] = common::rows();
    let mut edits = vec![];
    if to != Original {
        one["authorId"] = json!("a2");
        two["authorId"] = json!("a2");
    }
    if to == Restocked {
        two["stock"] = json!(7);
    } else {
        edits.push(if to == Original {
            Edit::put("authors", ada)
        } else {
            Edit::delete("authors", "a1")
        });
        edits.push(Edit::replace("books", "b1", one));
    }
    edits.push(Edit::replace("books", "b2", two));
    let before = s.view().revision();
    let out = s.apply(before.clone(), edits).unwrap();
    assert_eq!(out.changed, if to == Restocked { 1 } else { 3 });
    assert!(out.revision != before && out.revision == s.view().revision());
}

fn revisions(s: &Session) -> (Revision, Revision) {
    (s.saved().revision(), s.view().revision())
}

fn prepare(s: &mut Session) -> SaveId {
    let id = s.prepare_save(s.view().revision()).unwrap().unwrap();
    assert_eq!(s.status().save, Prepared(id.clone()));
    assert!(s.status().last.is_none());
    let before = revisions(s);
    assert!(matches!(s.resolve(id.clone()), Err(Busy)));
    assert!(revisions(s) == before);
    id
}

fn publish(s: &mut Session, id: &SaveId) {
    let before = revisions(s);
    let unchanged = |s: &Session, phase: &SaveState| {
        assert!(revisions(s) == before);
        assert_eq!(&s.status().save, phase);
        assert!(s.status().last.is_none());
    };
    for expected in [Prepared(id.clone()), Pending(id.clone())] {
        assert!(matches!(s.discard(s.view().revision()), Err(Busy)));
        unchanged(s, &expected);
        assert!(matches!(s.prepare_save(s.view().revision()), Err(Busy)));
        unchanged(s, &expected);
        if matches!(expected, Prepared(_)) {
            drop(s.publish_once(id.clone()));
            unchanged(s, &Pending(id.clone()));
        }
    }
    let Pending(found) = s.status().save else {
        panic!("missing pending save")
    };
    assert_eq!(&found, id);
    assert!(matches!(s.publish_once(found.clone()), Err(Busy)));
    unchanged(s, &Pending(id.clone()));
    assert!(matches!(s.cancel_save(found), Err(Busy)));
    unchanged(s, &Pending(id.clone()));
}

fn cached(s: &mut Session, id: &SaveId, saved: Catalog, live: Catalog, dirty: Keys) {
    state(s, saved, live, dirty, Idle, Some(id));
    let before = revisions(s);
    let last = s.status().last.unwrap();
    assert_eq!(s.resolve(last).unwrap(), Confirmed);
    assert!(revisions(s) == before);
    state(s, saved, live, dirty, Idle, Some(id));
}

fn settle(s: &mut Session, id: &SaveId, saved: Catalog, live: Catalog, dirty: Keys) {
    let before = s.view().revision();
    assert_eq!(s.resolve(id.clone()).unwrap(), Confirmed);
    assert!(s.view().revision() != before);
    cached(s, id, saved, live, dirty);
}

fn two_saves(later: Catalog, before_dispatch: bool) {
    let mut s = memory();
    let initial = s.view();
    edit(&mut s, Moved);
    let submitted = s.view();
    let id = prepare(&mut s);
    state(&s, Original, Moved, MOVE, Prepared(id.clone()), None);
    let dirty = if later == Original { &[][..] } else { MOVE };
    if before_dispatch {
        edit(&mut s, later);
        state(&s, Original, later, dirty, Prepared(id.clone()), None);
    }
    publish(&mut s, &id);
    if !before_dispatch {
        state(&s, Original, Moved, MOVE, Pending(id.clone()), None);
        edit(&mut s, later);
    }
    state(&s, Original, later, dirty, Pending(id.clone()), None);
    let live = s.view();
    assert!(live.revision() != initial.revision());
    settle(
        &mut s,
        &id,
        Moved,
        later,
        if later == Original { MOVE } else { SECOND },
    );
    assert!(s.saved().revision() != submitted.revision());
    assert!(s.saved().revision() != s.view().revision());
    check(&submitted, Moved, MOVE);
    let next = prepare(&mut s);
    let second = s.view();
    assert!(matches!(s.resolve(id.clone()), Err(Binding)));
    publish(&mut s, &next);
    settle(&mut s, &next, later, later, &[]);
    assert!(s.saved().revision() != second.revision());
    assert!(s.saved().revision() == s.view().revision());
    check(
        &second,
        later,
        if later == Original { MOVE } else { SECOND },
    );
    check(&initial, Original, &[]);
    check(&submitted, Moved, MOVE);
    check(&live, later, dirty);
}

fn discard_inverse() {
    let mut s = memory();
    let base = s.saved().revision();
    edit(&mut s, Moved);
    let moved = s.view();
    edit(&mut s, Original);
    let inverse = s.view();
    assert!(s.prepare_save(inverse.revision()).unwrap().is_none());
    assert!(s.view().revision() == inverse.revision());
    state(&s, Original, Original, &[], Idle, None);
    s.discard(inverse.revision()).unwrap();
    assert!(s.view().revision() != inverse.revision());
    assert!(s.saved().revision() == base);
    state(&s, Original, Original, &[], Idle, None);
    edit(&mut s, Moved);
    state(&s, Original, Moved, MOVE, Idle, None);
    check(&moved, Moved, MOVE);
    check(&inverse, Original, &[]);
}

fn expiry() {
    let mut s = memory();
    state(&s, Original, Original, &[], Idle, None);
    let initial = s.view().revision();
    assert!(matches!(
        s.apply(initial.clone(), vec![Edit::delete("authors", "a1")]),
        Err(Core(Error::Reference))
    ));
    let [(_, one), ..] = common::rows();
    let out = s
        .apply(initial.clone(), vec![Edit::put("books", one)])
        .unwrap();
    assert_eq!(out.changed, 0);
    assert!(out.revision == initial && s.view().revision() == initial);
    state(&s, Original, Original, &[], Idle, None);
    edit(&mut s, Moved);
    assert!(matches!(
        s.apply(initial.clone(), vec![Edit::delete("books", "b1")]),
        Err(Core(Error::Stale))
    ));
    drop(s.prepare_save(s.view().revision()).unwrap().unwrap());
    let Prepared(x) = s.status().save else {
        panic!("missing preparation")
    };
    let before = revisions(&s);
    assert!(matches!(s.resolve(x.clone()), Err(Busy)));
    assert!(revisions(&s) == before);
    state(&s, Original, Moved, MOVE, Prepared(x.clone()), None);
    let mut other = memory();
    edit(&mut other, Moved);
    let foreign = prepare(&mut other);
    assert!(matches!(s.publish_once(foreign.clone()), Err(Binding)));
    assert!(matches!(s.cancel_save(foreign.clone()), Err(Binding)));
    publish(&mut s, &x);
    assert!(matches!(s.resolve(foreign), Err(Binding)));
    settle(&mut s, &x, Moved, Moved, &[]);
    let clean = s.view().revision();
    assert!(s.prepare_save(clean.clone()).unwrap().is_none());
    cached(&mut s, &x, Moved, Moved, &[]);
    edit(&mut s, Restocked);
    cached(&mut s, &x, Moved, Restocked, SECOND);
    assert!(matches!(
        s.prepare_save(clean.clone()),
        Err(Core(Error::Stale))
    ));
    assert!(matches!(s.discard(clean), Err(Core(Error::Stale))));
    cached(&mut s, &x, Moved, Restocked, SECOND);
    let old = s.view();
    s.discard(old.revision()).unwrap();
    assert!(s.view().revision() != old.revision());
    check(&old, Restocked, SECOND);
    cached(&mut s, &x, Moved, Moved, &[]);
    edit(&mut s, Original);
    let y = prepare(&mut s);
    assert!(matches!(s.resolve(x.clone()), Err(Binding)));
    edit(&mut s, Moved);
    s.cancel_save(y.clone()).unwrap();
    for expired in [x.clone(), y.clone()] {
        assert!(matches!(s.resolve(expired.clone()), Err(Binding)));
        assert!(matches!(s.publish_once(expired), Err(Binding)));
    }
    state(&s, Moved, Moved, &[], Idle, None);
    edit(&mut s, Restocked);
    let z = prepare(&mut s);
    assert_ne!(z, x);
    assert_ne!(z, y);
    let reject_old = |s: &mut Session, phase: SaveState| {
        let before = revisions(s);
        for expired in [&x, &y] {
            assert!(matches!(s.resolve(expired.clone()), Err(Binding)));
            assert!(revisions(s) == before);
            match &phase {
                Idle => state(s, Restocked, Restocked, &[], Idle, Some(&z)),
                _ => {
                    assert_eq!(s.status().save, phase);
                    state(s, Moved, Restocked, SECOND, s.status().save, None);
                }
            }
        }
    };
    reject_old(&mut s, Prepared(z.clone()));
    publish(&mut s, &z);
    reject_old(&mut s, Pending(z.clone()));
    settle(&mut s, &z, Restocked, Restocked, &[]);
    reject_old(&mut s, Idle);
    cached(&mut s, &z, Restocked, Restocked, &[]);

    let mut fresh = memory();
    edit(&mut fresh, Moved);
    let id = prepare(&mut fresh);
    edit(&mut fresh, Restocked);
    let later = fresh.view();
    fresh.cancel_save(id).unwrap();
    assert!(fresh.view().revision() == later.revision());
    state(&fresh, Original, Restocked, MOVE, Idle, None);
    drop(fresh);
    state(&memory(), Original, Original, &[], Idle, None);
}

fn books(s: &Session, author: &str) -> Query {
    s.view()
        .collection("books")
        .unwrap()
        .find()
        .where_eq("authorId", author)
}

fn filtered() {
    let mut s = memory();
    edit(&mut s, Moved);
    let stale = books(&s, "a2");
    edit(&mut s, Original);
    edit(&mut s, Moved);
    let mut other = memory();
    edit(&mut other, Moved);
    let pinned = s.view();
    let base = s.saved().revision();
    let unchanged = |s: &Session| {
        assert!(s.view().revision() == pinned.revision() && s.saved().revision() == base);
        state(s, Original, Moved, MOVE, Idle, None);
    };
    for query in [stale, books(&other, "a2")] {
        assert!(matches!(
            s.update_many(query, |_| panic!("stale callback")),
            Err(Core(Error::Stale))
        ));
        unchanged(&s);
    }
    assert!(matches!(
        books(&s, "a2").update_many(|_| panic!("view callback")),
        Err(Error::ReadOnly)
    ));
    unchanged(&s);
    let mut calls = 0;
    let failed = s.update_many(books(&s, "a2"), |doc| {
        calls += 1;
        if calls == 1 {
            assert!(doc["id"] == "b1");
            doc["stock"] = 7.into();
            Ok(())
        } else {
            assert!(doc["id"] == "b2");
            Err(Error::Callback("stop"))
        }
    });
    assert!(matches!(failed, Err(Core(Error::Callback("stop")))));
    assert_eq!(calls, 2);
    unchanged(&s);
    for (author, count) in [("a1", 0), ("a2", 2)] {
        let mut calls = 0;
        let result = s
            .update_many(books(&s, author), |_| {
                calls += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(calls, count);
        assert_eq!(result.changed, 0);
        unchanged(&s);
    }
    let outcome = s
        .update_many(books(&s, "a2"), |doc| {
            doc["stock"] = 7.into();
            Ok(())
        })
        .unwrap();
    assert_eq!(outcome.changed, 2);
    assert!(outcome.revision == s.view().revision() && outcome.revision != pinned.revision());
    state(&s, Original, Both, MOVE, Idle, None);
    let id = prepare(&mut s);
    publish(&mut s, &id);
    settle(&mut s, &id, Both, Both, &[]);
    check(&pinned, Moved, MOVE);
}

#[test]
fn memory_session() {
    for later in [Restocked, Original] {
        two_saves(later, true);
        two_saves(later, false);
    }
    discard_inverse();
    expiry();
    filtered();
    passed::check(|| {});
}
