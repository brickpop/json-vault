//! One public Session journey for both registered stores.
mod registration;

use super::{
    common::rows,
    journey::{approve, change, expect_stock, linked, password, save_change, schema},
};
use json_vault::{
    Database, DbSchema, Edit, Error, Limits, Model, Protection, Registered, Revision, SaveId,
    SaveState::{self, Idle, Pending, Prepared},
    Session,
    SessionError::{self, Binding, Busy, Core, Store as Storage},
    Settlement::{Confirmed, Unresolved},
    Type, View,
    store::{Client, ClientError, Head, Prepared as Plan, Store, VerifiedResolution},
};
use std::cell::{Cell, RefCell};

type Editor<'a, S> = Session<Registered<'a, S>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Catalog {
    Original,
    Moved,
    Restocked,
}
use Catalog::{Moved, Original, Restocked};

fn client() -> Client {
    Client::new(password()).unwrap()
}
fn seed<S: Store>(store: &S) -> Head {
    let writer = client();
    let db = Database::memory(schema(), rows().into()).unwrap();
    let base = writer.trusted_absence(store).unwrap();
    save_change(&writer, store, &base, &db.view(), |c, k| {
        approve_live(Original, c, k)
    })
}
fn open<'a, S: Store>(store: &'a S, writer: &'a mut Client, head: &Head) -> Editor<'a, S> {
    Session::open_store(store, writer, head, schema(), Limits::default()).unwrap()
}
fn check(view: &View, want: Catalog, base: Catalog) {
    expect_stock(
        view,
        want != Original,
        if want == Restocked { 7 } else { 0 },
    );
    let mut keys = view.dirty_keys();
    keys.sort();
    let expected: &[(&str, &str)] = if want == base {
        &[]
    } else if want == Original || base == Original {
        &[("authors", "a1"), ("books", "b1"), ("books", "b2")]
    } else {
        &[("books", "b2")]
    };
    assert!(
        keys.iter()
            .map(|(c, id)| (c.as_str(), id.as_str()))
            .eq(expected.iter().copied())
    );
}
fn reopen<S: Store>(store: &S, head: &Head, want: Catalog) -> View {
    let (db, _) = client()
        .open(store, head, schema(), Limits::default())
        .unwrap();
    check(&db.view(), want, want);
    db.view()
}
fn state<S: Store>(
    s: &Editor<S>,
    head: &Head,
    saved: Catalog,
    live: Catalog,
    phase: SaveState,
    last: Option<&SaveId>,
) {
    assert!(s.confirmed_head() == *head);
    check(&s.saved(), saved, saved);
    check(&s.view(), live, saved);
    let status = s.status();
    assert!(status.save == phase && status.last.as_ref() == last);
    assert_eq!(status.dirty, live != saved);
    assert_eq!(status.protection, Protection::MemoryOnly);
}
fn revisions<S: Store>(s: &Editor<S>) -> (Revision, Revision) {
    (s.saved().revision(), s.view().revision())
}
fn edit<S: Store>(s: &mut Editor<S>, next: Catalog) {
    let edits = if next == Restocked {
        let mut book = rows()[1].1.clone();
        book["authorId"] = "a2".into();
        book["stock"] = 7.into();
        vec![Edit::replace("books", "b2", book)]
    } else {
        linked(next == Moved)
    };
    let n = edits.len();
    let out = s.apply(s.view().revision(), edits).unwrap();
    assert!(out.changed == n && out.revision == s.view().revision());
}

fn approve_live(live: Catalog, collection: &str, id: &str) -> bool {
    assert!(
        approve(collection, id) && (live == Original || (collection, id) != ("authors", "a1")),
        "unexpected approval request"
    );
    true
}

fn prepare<S: Store>(s: &mut Editor<S>, live: Catalog) -> (SaveId, Head) {
    let seen = RefCell::new(Vec::new());
    let id = s
        .prepare_store_save(s.view().revision(), |c, k| {
            seen.borrow_mut().push(format!("{c}/{k}"));
            approve_live(live, c, k)
        })
        .unwrap()
        .unwrap();
    let mut ids = seen.into_inner();
    ids.sort();
    let mut expected = vec!["authors/a2", "books/b1", "books/b2"];
    if live == Original {
        expected.insert(0, "authors/a1");
    }
    assert!(ids == expected);
    assert!(s.status().save == Prepared(id.clone()) && s.status().last.is_none());
    let target = s.target(id.clone()).unwrap();
    let prior = s.confirmed_head();
    assert!(target != prior && target.vault_id() == prior.vault_id());
    (id, target)
}

fn deny<S: Store>(s: &mut Editor<S>, book: &str) {
    let before = revisions(s);
    let denied = Cell::new(false);
    let result = s.prepare_store_save(s.view().revision(), |c, k| {
        approve_live(Moved, c, k);
        assert!(!denied.get());
        if (c, k) == ("books", book) {
            denied.set(true);
            false
        } else {
            true
        }
    });
    assert!(denied.get() && matches!(result, Err(Storage(ClientError::DisclosureDenied))));
    assert!(revisions(s) == before);
}
fn no_approval(_: &str, _: &str) -> bool {
    panic!("unexpected approval")
}

fn pending<S: Store>(s: &mut Editor<S>, id: &SaveId, target: &Head) {
    let before = revisions(s);
    let Pending(found) = s.status().save else {
        panic!("missing pending operation")
    };
    assert!(found == *id && s.target(found.clone()).unwrap() == *target);
    assert!(matches!(s.publish_once(found.clone()), Err(Busy)));
    assert!(matches!(s.cancel_save(found.clone()), Err(Busy)));
    assert!(matches!(s.discard(s.view().revision()), Err(Busy)));
    assert!(matches!(
        s.prepare_store_save(s.view().revision(), no_approval),
        Err(Busy)
    ));
    assert!(s.status().save == Pending(found) && revisions(s) == before);
}

fn settle<S: Store>(
    s: &mut Editor<S>,
    store: &S,
    id: &SaveId,
    target: &Head,
    saved: Catalog,
    live: Catalog,
) {
    let prior = s.confirmed_head();
    let before = revisions(s);
    assert!(matches!(s.resolve(id.clone()), Ok(Confirmed)));
    state(s, target, saved, live, Idle, Some(id));
    let after = revisions(s);
    assert!(before.0 != after.0 && before.1 != after.1);
    assert!(matches!(s.target(id.clone()), Err(Busy)));
    assert!(matches!(s.resolve(id.clone()), Ok(Confirmed)));
    assert!(revisions(s) == after);
    state(s, target, saved, live, Idle, Some(id));
    reopen(store, target, saved);
    assert!(matches!(
        client().open(store, &prior, schema(), Limits::default()),
        Err(ClientError::Conflict)
    ));
}

fn two_saves<S: Store>(store: &S, later: Catalog, early: bool) {
    let a = seed(store);
    let mut writer = client();
    let mut s = open(store, &mut writer, &a);
    state(&s, &a, Original, Original, Idle, None);
    edit(&mut s, Moved);
    let held = s.view();
    let (id, b) = prepare(&mut s, Moved);
    reopen(store, &a, Original);
    if early {
        edit(&mut s, later);
    }
    let live = if early { later } else { Moved };
    state(&s, &a, Original, live, Prepared(id.clone()), None);
    let at_dispatch = revisions(&s);
    drop(s.publish_once(id.clone()));
    let Pending(recovered) = s.status().save else {
        panic!("missing pending operation")
    };
    assert!(recovered == id && s.target(recovered.clone()).unwrap() == b);
    assert!(revisions(&s) == at_dispatch);
    let id = recovered;
    state(&s, &a, Original, live, Pending(id.clone()), None);
    if !early {
        edit(&mut s, later);
    }
    let before = revisions(&s);
    store
        .with_exclusive(|_| {
            for _ in 0..2 {
                assert!(matches!(s.resolve(id.clone()), Ok(Unresolved)));
                pending(&mut s, &id, &b);
                state(&s, &a, Original, later, Pending(id.clone()), None);
                assert!(before == revisions(&s));
            }
        })
        .unwrap();
    settle(&mut s, store, &id, &b, Moved, later);
    assert!(held.revision() != s.saved().revision());
    check(&held, Moved, Original);
    if later == Restocked {
        let settled = revisions(&s);
        deny(&mut s, "b1");
        state(&s, &b, Moved, Restocked, Idle, Some(&id));
        assert!(matches!(s.resolve(id.clone()), Ok(Confirmed)));
        assert!(revisions(&s) == settled);
        state(&s, &b, Moved, Restocked, Idle, Some(&id));
        reopen(store, &b, Moved);
    }
    let (next, c) = prepare(&mut s, later);
    reopen(store, &b, Moved);
    assert!(c != a && next != id && matches!(s.target(id), Err(Binding)));
    s.publish_once(next.clone()).unwrap();
    state(&s, &b, Moved, later, Pending(next.clone()), None);
    settle(&mut s, store, &next, &c, later, later);
    check(&held, Moved, Original);
}

fn pending_owner<S: Store>(store: &S) -> View {
    let a = seed(store);
    let mut writer = client();
    let (db, base) = writer.open(store, &a, schema(), Limits::default()).unwrap();
    let view = change(&db, true);
    let Plan::Change { plan, receipt } = writer
        .prepare(store, &base, view.revision(), &view, |c, k| {
            approve_live(Moved, c, k)
        })
        .unwrap()
    else {
        panic!("missing plan")
    };
    let b = receipt.target();
    let mut attempt = writer.retain_attempt(store, receipt, &base, &view).unwrap();
    attempt.mark_dispatch_possible().unwrap();
    drop(writer.publish(store, plan, &mut attempt));
    reopen(store, &b, Moved);
    assert!(matches!(
        Session::open_store(store, &mut writer, &a, schema(), Limits::default()),
        Err(Storage(ClientError::Busy))
    ));
    assert!(matches!(
        client().resolve_and_verify(store, &mut attempt, schema(), Limits::default()),
        Err(ClientError::Binding)
    ));
    assert!(matches!(
        writer.resolve_and_verify(store, &mut attempt, schema(), Limits::default()),
        Ok(VerifiedResolution::Confirmed)
    ));
    assert!(attempt.promote_submitted_once().unwrap() == b);
    assert!(attempt.promote_submitted_once().is_err());
    reopen(store, &b, Moved);
    let s = open(store, &mut writer, &b);
    state(&s, &b, Moved, Moved, Idle, None);
    s.saved()
}

fn preparation<S: Store>(store: &S, other: &S) {
    let a = seed(store);
    let foreign = seed(other);
    let mut writer = client();
    let wrong = DbSchema::new(2)
        .add_model(Model::closed("authors").primary_key("id", Type::Text))
        .build()
        .unwrap();
    assert!(Session::open_store(store, &mut writer, &a, wrong, Limits::default()).is_err());
    assert!(
        Session::open_store(store, &mut writer, &foreign, schema(), Limits::default()).is_err()
    );
    let mut bad = Client::new("other-synthetic-password".into()).unwrap();
    assert!(Session::open_store(store, &mut bad, &a, schema(), Limits::default()).is_err());
    reopen(store, &a, Original);
    let mut second = client();
    let mut peer = open(other, &mut second, &foreign);
    edit(&mut peer, Moved);
    let (foreign_id, _) = prepare(&mut peer, Moved);

    let mut s = open(store, &mut writer, &a);
    let initial = s.view();
    assert!(
        s.prepare_store_save(initial.revision(), no_approval)
            .unwrap()
            .is_none()
    );
    edit(&mut s, Moved);
    let before = revisions(&s);
    assert!(matches!(
        s.prepare_store_save(initial.revision(), no_approval),
        Err(Core(Error::Stale))
    ));
    deny(&mut s, "b2");
    let unchanged = |s: &Editor<S>| {
        assert!(revisions(s) == before);
        state(s, &a, Original, Moved, Idle, None);
        reopen(store, &a, Original);
    };
    unchanged(&s);
    #[cfg(panic = "unwind")]
    {
        let calls = Cell::new(0);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            s.prepare_store_save(s.view().revision(), |c, k| {
                approve_live(Moved, c, k);
                calls.set(calls.get() + 1);
                if calls.get() == 2 {
                    panic!("interrupted approval");
                }
                true
            })
        }));
        let Err(payload) = result else {
            panic!("missing approval interruption")
        };
        assert_eq!(calls.get(), 2);
        assert!(payload.downcast_ref::<&str>() == Some(&"interrupted approval"));
        unchanged(&s);
    }
    let (cancelled, _) = prepare(&mut s, Moved);
    s.cancel_save(cancelled.clone()).unwrap();
    unchanged(&s);
    let (current, target) = prepare(&mut s, Moved);
    for invalid in [cancelled, foreign_id] {
        assert!(matches!(s.target(invalid.clone()), Err(Binding)));
        assert!(matches!(s.publish_once(invalid.clone()), Err(Binding)));
        assert!(matches!(s.resolve(invalid), Err(Binding)));
        assert!(s.target(current.clone()).unwrap() == target);
    }
    drop(s);
    state(
        &open(store, &mut writer, &a),
        &a,
        Original,
        Original,
        Idle,
        None,
    );
    reopen(store, &a, Original);
    drop(peer);
    reopen(other, &foreign, Original);
}

fn refusal<S: Store>(store: &S, lose_reply: bool) {
    let a = seed(store);
    let mut writer = client();
    let mut s = open(store, &mut writer, &a);
    edit(&mut s, Moved);
    let (id, _) = prepare(&mut s, Moved);
    edit(&mut s, Restocked);
    let before = revisions(&s);
    store
        .with_exclusive(|_| {
            let result = s.publish_once(id.clone());
            if lose_reply {
                drop(result)
            } else {
                assert!(matches!(result, Err(Storage(ClientError::Busy))))
            }
        })
        .unwrap();
    for _ in 0..2 {
        state(&s, &a, Original, Restocked, Idle, Some(&id));
        assert!(matches!(
            s.resolve(id.clone()),
            Err(Storage(ClientError::Busy))
        ));
        assert!(revisions(&s) == before);
    }
    reopen(store, &a, Original);
    let (next, target) = prepare(&mut s, Restocked);
    assert!(next != id);
    s.publish_once(next.clone()).unwrap();
    settle(&mut s, store, &next, &target, Restocked, Restocked);
    drop(s);
    state(
        &open(store, &mut writer, &target),
        &target,
        Restocked,
        Restocked,
        Idle,
        None,
    );
    assert!(matches!(
        Session::open_store(store, &mut writer, &a, schema(), Limits::default()),
        Err(Storage(ClientError::Conflict))
    ));
}

enum Race {
    BeforeDispatch,
    BeforeObservation,
    AfterConfirmation,
}
fn competing<S: Store>(store: &S, when: Race) {
    let a = seed(store);
    let mut writer = client();
    let mut s = open(store, &mut writer, &a);
    edit(&mut s, Moved);
    let (id, b) = prepare(&mut s, Moved);
    edit(&mut s, Restocked);
    let early = matches!(when, Race::BeforeDispatch);
    if !early {
        s.publish_once(id.clone()).unwrap();
    }
    if matches!(when, Race::AfterConfirmation) {
        settle(&mut s, store, &id, &b, Moved, Restocked);
    }
    let before = revisions(&s);
    let rival = client();
    let (db, base) = rival
        .open(
            store,
            if early { &a } else { &b },
            schema(),
            Limits::default(),
        )
        .unwrap();
    let winner = save_change(&rival, store, &base, &change(&db, early), |c, k| {
        approve_live(if early { Moved } else { Original }, c, k)
    });
    assert!(winner != b && winner != a);
    match when {
        Race::BeforeDispatch => {
            assert!(matches!(
                s.publish_once(id.clone()),
                Err(Storage(ClientError::Conflict))
            ));
            for _ in 0..2 {
                assert!(matches!(
                    s.resolve(id.clone()),
                    Err(Storage(ClientError::Conflict))
                ));
                state(&s, &a, Original, Restocked, Idle, Some(&id));
            }
        }
        Race::BeforeObservation => {
            for _ in 0..2 {
                assert!(matches!(s.resolve(id.clone()), Ok(Unresolved)));
                pending(&mut s, &id, &b);
                state(&s, &a, Original, Restocked, Pending(id.clone()), None);
            }
        }
        Race::AfterConfirmation => {
            assert!(matches!(s.resolve(id.clone()), Ok(Confirmed)));
            assert!(matches!(
                s.prepare_store_save(s.view().revision(), |c, k| approve_live(Restocked, c, k)),
                Err(Storage(ClientError::Conflict))
            ));
            assert!(matches!(s.resolve(id.clone()), Ok(Confirmed)));
            state(&s, &b, Moved, Restocked, Idle, Some(&id));
            assert!(matches!(
                client().open(store, &b, schema(), Limits::default()),
                Err(ClientError::Conflict)
            ));
        }
    }
    assert!(before == revisions(&s));
    let held = s.view();
    drop(s);
    reopen(store, &winner, if early { Moved } else { Original });
    if matches!(when, Race::BeforeObservation) {
        check(&held, Restocked, Original);
        // Inspecting the winner cannot release the stranded publisher.
        let (db, base) = writer
            .open(store, &winner, schema(), Limits::default())
            .unwrap();
        let draft = change(&db, true);
        assert!(matches!(
            writer.prepare(store, &base, draft.revision(), &draft, no_approval),
            Err(ClientError::Busy)
        ));
        assert!(matches!(
            Session::open_store(store, &mut writer, &winner, schema(), Limits::default()),
            Err(Storage(ClientError::Busy))
        ));
    }
}

pub(super) fn run<S: Store + 'static>(fresh: impl Fn(&str) -> S) -> View {
    let mut memory = Session::memory(schema(), rows().into(), Limits::default()).unwrap();
    let rev = memory.view().revision();
    assert!(Session::prepare_save(&mut memory, rev).unwrap().is_none());
    let _: fn(&mut Session, Revision) -> Result<Option<SaveId>, SessionError> =
        Session::prepare_save;

    registration::check_switch(fresh("registration.git"));
    preparation(&fresh("approval.git"), &fresh("foreign.git"));
    two_saves(&fresh("early.git"), Restocked, true);
    two_saves(&fresh("late.git"), Restocked, false);
    two_saves(&fresh("inverse.git"), Original, true);
    two_saves(&fresh("undo.git"), Original, false);
    refusal(&fresh("busy.git"), false);
    refusal(&fresh("lost.git"), true);
    competing(&fresh("conflict.git"), Race::BeforeDispatch);
    competing(&fresh("pending.git"), Race::BeforeObservation);
    competing(&fresh("confirmed.git"), Race::AfterConfirmation);
    pending_owner(&fresh("owner.git"))
}
