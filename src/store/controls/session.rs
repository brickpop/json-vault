//! Exercise the real bindings, counting adapter calls independently of save status.
use super::*;
use crate::{
    Registered, SaveId, SaveState, Session, SessionError as E, Settlement, Terminal, session::Stop,
};
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

thread_local! {
    pub(in crate::store) static PROMOTIONS: Cell<usize> = const { Cell::new(0) };
    pub(in crate::store) static VERIFIED: Cell<usize> = const { Cell::new(0) };
}

struct Meter<S> {
    inner: S,
    alternate: Registration,
    swapped: Cell<bool>,
    calls: Cell<usize>,
    fail_exit: Cell<bool>,
    expect_verified: Cell<bool>,
}
impl<S> Meter<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            alternate: Registration::default(),
            swapped: Cell::default(),
            calls: Cell::default(),
            fail_exit: Cell::default(),
            expect_verified: Cell::default(),
        }
    }
    fn count(&self) {
        self.calls.set(self.calls.get() + 1);
    }
}
impl<S: Store + 'static> Store for Meter<S> {
    type Condition = S::Condition;
    type Plan = S::Plan;
    type Receipt = S::Receipt;
    type Guard<'a>
        = S::Guard<'a>
    where
        Self: 'a;
    fn registration(&self) -> &Registration {
        self.count();
        if self.swapped.get() {
            &self.alternate
        } else {
            self.inner.registration()
        }
    }
    fn scope(&self) -> Id {
        self.count();
        self.inner.scope()
    }
    fn with_exclusive<R>(
        &self,
        f: impl FnOnce(&mut Self::Guard<'_>) -> R,
    ) -> Result<R, StoreError> {
        self.count();
        let reply = self.inner.with_exclusive(|guard| {
            let before = VERIFIED.get();
            let reply = f(guard);
            if self.expect_verified.take() {
                assert_eq!(VERIFIED.get(), before + 1);
            }
            reply
        })?;
        if self.fail_exit.take() {
            Err(StoreError::Io)
        } else {
            Ok(reply)
        }
    }
}

type Editor<'a, S> = Session<Registered<'a, S>>;
fn start<'a, S: Store>(s: &'a S, c: &'a mut Client, h: &Head) -> Editor<'a, S> {
    Session::open_store(s, c, h, schema(), Limits::default()).unwrap()
}
fn update<S: Store>(s: &mut Editor<S>, n: i64) {
    let mut row = common::rows()[0].1.clone();
    row["stock"] = n.into();
    s.apply(
        s.view().revision(),
        vec![crate::Edit::replace("books", "b1", row)],
    )
    .unwrap();
}
fn save<S: Store>(s: &mut Editor<S>) -> SaveId {
    let approvals = Cell::new(0);
    let id = trace(&[Prepare], None, || {
        s.prepare_store_save(s.view().revision(), |_, _| {
            approvals.set(approvals.get() + 1);
            true
        })
        .unwrap()
        .unwrap()
    });
    assert_eq!(approvals.get(), 4);
    id
}
fn interrupted(f: impl FnOnce()) {
    let error = catch_unwind(AssertUnwindSafe(f)).unwrap_err();
    assert_eq!(error.downcast_ref::<&str>(), Some(&"session interruption"));
}

#[test]
fn observed_base_survives_winner() {
    git_at(|s, path| repair(git::contender(s, path)));
    with_snapshot(|s| repair(memory::contender(s)));
}
fn repair<S: Store + 'static>(inner: S) {
    let store = Meter::new(inner);
    let inner = &store.inner;
    let a = genesis(&store);
    let mut c = client();
    let mut s = start(&store, &mut c, &a);
    let saved = s.saved();
    update(&mut s, 12);
    let id = save(&mut s);
    let b = s.target(id.clone()).unwrap();
    update(&mut s, 13);
    let live = s.view();
    trace(&[Preflight, Dispatch, Final, Returned], None, || {
        drop(s.publish_once(id.clone()))
    });
    s.stop_at(Stop::Recorded);
    trace(&[Observe], None, || {
        interrupted(|| drop(s.resolve(id.clone())))
    });

    // Advance the actual store after authentication and before installation.
    let rival = client();
    let (db, base) = open(&rival, inner, &b);
    let (plan, mut retained) = prepare(&rival, inner, &base, &edit(&db, 14));
    rival.publish(inner, plan, &mut retained).unwrap();
    assert_eq!(
        settle(&rival, inner, &mut retained),
        VerifiedResolution::Confirmed
    );
    let winner = retained.promote_submitted_once().unwrap();
    let calls = store.calls.get();
    PROMOTIONS.set(0);
    trace(&[], None, || {
        s.with_bad_suffix(|s| {
            for _ in 0..2 {
                assert_eq!(s.resolve(id.clone()), Err(E::HandoverIncomplete));
                assert_eq!(
                    s.status().save,
                    SaveState::Finishing(id.clone(), Terminal::Confirmed)
                );
                assert_eq!(s.status().last, None);
                assert_eq!(s.confirmed_head(), a);
                assert_eq!(s.target(id.clone()).unwrap(), b);
                assert_eq!(s.saved().revision(), saved.revision());
                assert_eq!(s.view().revision(), live.revision());
                stock(&s.saved(), 3);
                stock(&s.view(), 13);
                assert!(s.status().dirty);
                assert!(matches!(s.apply(live.revision(), vec![]), Err(E::Busy)));
                assert_eq!(s.cancel_save(id.clone()), Err(E::Busy));
                assert_eq!(s.discard(live.revision()), Err(E::Busy));
                assert_eq!(s.publish_once(id.clone()), Err(E::Busy));
                assert_eq!(
                    s.prepare_store_save(live.revision(), |_, _| panic!()),
                    Err(E::Busy)
                );
            }
        });
        s.stop_at(Stop::Staged);
        interrupted(|| drop(s.resolve(id.clone())));
        assert_eq!(s.confirmed_head(), a);
        assert_eq!(PROMOTIONS.get(), 0);
        s.stop_at(Stop::Installed);
        interrupted(|| drop(s.resolve(id.clone())));
        assert_eq!(s.status().last, Some(id.clone()));
        assert_eq!(s.status().save, SaveState::Idle);
        assert_eq!(s.confirmed_head(), b);
        stock(&s.saved(), 12);
        stock(&s.view(), 13);
        assert_eq!(s.view().dirty_keys().len(), 1);
        assert_eq!(s.resolve(id.clone()), Ok(Settlement::Confirmed));
        assert_eq!(PROMOTIONS.get(), 1);
        assert_eq!(store.calls.get(), calls);
    });
    assert_eq!(
        s.prepare_store_save(s.view().revision(), |_, _| true),
        Err(E::Store(ClientError::Conflict))
    );
    assert_eq!(s.status().last, Some(id));
    stock(&open(&client(), inner, &winner).0.view(), 14);
}

#[test]
fn original_owner_and_guard_exit() {
    git_at(|s, path| original(git::contender(s, path)));
    with_snapshot(|s| original(memory::contender(s)));
}
fn original<S: Store + 'static>(s: S) {
    let store = Meter::new(s);
    let a = genesis(&store);
    let mut c = client();
    let (db, base) = open(&c, &store, &a);
    let (plan, mut retained) = prepare(&c, &store, &base, &edit(&db, 12));
    let target = plan.record.target.clone();
    trace(&[Preflight, Dispatch, Final, Returned], None, || {
        drop(c.publish(&store, plan, &mut retained))
    });
    let calls = store.calls.get();
    assert!(matches!(
        Session::open_store(&store, &mut c, &a, schema(), Limits::default()),
        Err(E::Store(ClientError::Busy))
    ));
    assert_eq!(store.calls.get(), calls);
    assert_eq!(
        client().resolve_and_verify(&store, &mut retained, schema(), Limits::default()),
        Err(ClientError::Binding)
    );
    trace(&[Observe], None, || {
        assert_eq!(
            settle(&c, &store, &mut retained),
            VerifiedResolution::Confirmed
        )
    });
    assert_eq!(retained.promote_submitted_once().unwrap(), target);
    assert!(retained.promote_submitted_once().is_err());
    stock(&open(&client(), &store, &target).0.view(), 12);
    let mut session = start(&store, &mut c, &target);
    update(&mut session, 13);
    let id = save(&mut session);
    store.swapped.set(true);
    trace(&[], None, || {
        assert_eq!(
            session.publish_once(id.clone()),
            Err(E::Store(ClientError::Binding))
        )
    });
    assert_eq!(session.status().save, SaveState::Prepared(id.clone()));
    session.cancel_save(id).unwrap();
    store.swapped.set(false);
    let id = save(&mut session);
    store.fail_exit.set(true);
    trace(&[Preflight, Dispatch, Final, Returned], None, || {
        assert_eq!(
            session.publish_once(id.clone()),
            Err(E::Store(ClientError::Io))
        )
    });
    update(&mut session, 15);
    let live = session.view();
    let saved = session.saved();
    let observed = session.target(id.clone()).unwrap();
    PROMOTIONS.set(0);
    store.swapped.set(true);
    trace(&[], None, || {
        assert_eq!(session.resolve(id.clone()), Ok(Settlement::Unresolved))
    });
    store.swapped.set(false);
    store.fail_exit.set(true);
    store.expect_verified.set(true);
    trace(&[Observe], None, || {
        assert_eq!(session.resolve(id.clone()), Ok(Settlement::Unresolved))
    });
    assert!(!store.fail_exit.get());
    assert!(!store.expect_verified.get());
    assert_eq!(session.status().save, SaveState::Pending(id.clone()));
    assert_eq!(session.confirmed_head(), target);
    assert_eq!(session.target(id.clone()).unwrap(), observed);
    assert_eq!(session.view().revision(), live.revision());
    assert_eq!(session.saved().revision(), saved.revision());
    stock(&session.view(), 15);
    assert_eq!(session.publish_once(id.clone()), Err(E::Busy));
    assert_eq!(PROMOTIONS.get(), 0);
    store.expect_verified.set(true);
    trace(&[Observe], None, || {
        assert_eq!(session.resolve(id), Ok(Settlement::Confirmed))
    });
    assert!(!store.expect_verified.get());
    assert_eq!(session.confirmed_head(), observed);
    stock(&session.saved(), 13);
    stock(&session.view(), 15);
    assert_eq!(PROMOTIONS.get(), 1);
}

#[derive(Clone, Copy)]
enum End {
    Idle,
    Prepared,
    Pending,
    Confirmed,
    Refused,
    Unchanged,
    Complete,
}

#[test]
fn drop_readiness() {
    use End::*;
    for end in [
        Idle, Prepared, Pending, Confirmed, Refused, Unchanged, Complete,
    ] {
        with_git(|s| check_drop(s, end, true));
        with_snapshot(|s| check_drop(s, end, false));
    }
}
fn check_drop<S: Store>(store: &S, end: End, git: bool) {
    use End::*;
    use json_vault_git_engine::hooks::{self, Step};
    let a = genesis(store);
    let mut c = client();
    let mut s = start(store, &mut c, &a);
    update(&mut s, 12);
    let held = s.view();
    let mut current = a.clone();
    PROMOTIONS.set(0);
    if !matches!(end, Idle) {
        let id = save(&mut s);
        match end {
            Idle => unreachable!(),
            Prepared => assert_eq!(s.status().save, SaveState::Prepared(id)),
            Refused => {
                s.stop_at(Stop::Recorded);
                store
                    .with_exclusive(|_| {
                        trace(&[], None, || {
                            interrupted(|| drop(s.publish_once(id.clone())))
                        })
                    })
                    .unwrap();
                assert_eq!(s.status().save, SaveState::Finishing(id, Terminal::Refused));
            }
            Unchanged => {
                let _scope = hooks::scope();
                if git {
                    hooks::checkpoints(|step| !matches!(step, Step::Before));
                } else {
                    memory::stop();
                }
                trace(&[Preflight, Dispatch, Final], None, || {
                    assert_eq!(
                        s.publish_once(id.clone()),
                        Err(E::Store(ClientError::Unknown))
                    )
                });
                s.stop_at(Stop::Recorded);
                trace(&[Observe], None, || {
                    interrupted(|| drop(s.resolve(id.clone())))
                });
                assert_eq!(
                    s.status().save,
                    SaveState::Finishing(id, Terminal::Unchanged)
                );
            }
            Pending | Confirmed | Complete => {
                current = s.target(id.clone()).unwrap();
                trace(&[Preflight, Dispatch, Final, Returned], None, || {
                    drop(s.publish_once(id.clone()))
                });
                assert_eq!(s.status().save, SaveState::Pending(id.clone()));
                if matches!(end, Confirmed) {
                    s.stop_at(Stop::Recorded);
                    trace(&[Observe], None, || {
                        interrupted(|| drop(s.resolve(id.clone())))
                    });
                    assert_eq!(
                        s.status().save,
                        SaveState::Finishing(id, Terminal::Confirmed)
                    );
                } else if matches!(end, Complete) {
                    trace(&[Observe], None, || {
                        assert_eq!(s.resolve(id), Ok(Settlement::Confirmed))
                    });
                }
            }
        }
    }
    trace(&[], None, || drop(s));
    assert_eq!(PROMOTIONS.get(), usize::from(matches!(end, Complete)));
    stock(&held, 12);
    let (db, base) = open(&c, store, &current);
    stock(&db.view(), if current == a { 3 } else { 12 });
    if matches!(end, Pending | Confirmed) {
        let draft = edit(&db, 17);
        assert!(matches!(
            c.prepare(store, &base, draft.revision(), &draft, |_, _| panic!()),
            Err(ClientError::Busy)
        ));
        assert!(matches!(
            Session::open_store(store, &mut c, &current, schema(), Limits::default()),
            Err(E::Store(ClientError::Busy))
        ));
    } else {
        assert_eq!(start(store, &mut c, &current).confirmed_head(), current);
    }
}

#[test]
fn retry_and_save_again() {
    with_git(retry);
    with_snapshot(retry);
}
fn retry<S: Store>(store: &S) {
    let a = genesis(store);
    let prior = payload(store);
    let mut c = client();
    let mut s = start(store, &mut c, &a);
    update(&mut s, 12);
    let rev = s.view().revision();
    trace(&[], None, || {
        assert_eq!(
            s.prepare_store_save(rev.clone(), |_, _| false),
            Err(E::Store(ClientError::DisclosureDenied))
        )
    });
    s.stop_at(Stop::BeforePrepare);
    trace(&[Prepare], None, || {
        interrupted(|| drop(s.prepare_store_save(rev.clone(), |_, _| true)))
    });
    assert_eq!(s.status().save, SaveState::Idle);
    s.stop_at(Stop::Prepared);
    trace(&[Prepare], None, || {
        interrupted(|| drop(s.prepare_store_save(rev.clone(), |_, _| true)))
    });
    let SaveState::Prepared(id) = s.status().save else {
        panic!()
    };
    trace(&[], None, || {
        store
            .with_exclusive(|_| {
                assert_eq!(s.publish_once(id.clone()), Err(E::Store(ClientError::Busy)))
            })
            .unwrap();
        assert_eq!(s.resolve(id), Err(E::Store(ClientError::Busy)));
    });
    let b = save(&mut s);
    update(&mut s, 13);
    PROMOTIONS.set(0);
    trace(&[Preflight, Dispatch, Final, Returned], None, || {
        drop(s.publish_once(b.clone()))
    });
    trace(&[Observe], Some((Observe, prior)), || {
        assert_eq!(s.resolve(b.clone()), Ok(Settlement::Unresolved))
    });
    assert_eq!(PROMOTIONS.get(), 0);
    assert_eq!(s.confirmed_head(), a);
    trace(&[Observe], None, || {
        assert_eq!(s.resolve(b.clone()), Ok(Settlement::Confirmed))
    });
    trace(&[], None, || {
        assert_eq!(
            s.prepare_store_save(s.view().revision(), |_, _| false),
            Err(E::Store(ClientError::DisclosureDenied))
        );
        assert_eq!(s.resolve(b), Ok(Settlement::Confirmed));
    });
    assert_eq!(PROMOTIONS.get(), 1);
    let next = save(&mut s);
    let head = s.target(next.clone()).unwrap();
    trace(
        &[Preflight, Dispatch, Final, Returned, Observe],
        None,
        || {
            s.publish_once(next.clone()).unwrap();
            assert_eq!(s.resolve(next), Ok(Settlement::Confirmed));
        },
    );
    assert_eq!(PROMOTIONS.get(), 2);
    assert_eq!(s.confirmed_head(), head);
    assert!(!s.status().dirty);
    stock(&open(&client(), store, &head).0.view(), 13);
}
