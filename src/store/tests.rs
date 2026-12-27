use super::*;
use std::cell::{Cell, RefCell, RefMut};

#[derive(Default, Copy, Clone, PartialEq, Eq)]
enum Fault {
    #[default]
    None,
    Skip,
    Fail,
    Twice,
    WrongTarget,
    WrongScope,
    Lost,
}

#[derive(Default)]
struct Fixture {
    registration: Registration,
    entries: Cell<usize>,
    scope: Cell<Id>,
    state: RefCell<State>,
}
#[derive(Default)]
struct State {
    fault: Fault,
    installed: Option<Write>,
    staged: usize,
    observations: usize,
}
#[derive(Clone)]
struct Write {
    attempt: Attempt,
    bytes: Arc<Payload>,
}
impl Bound for Write {
    fn attempt(&self) -> &Attempt {
        &self.attempt
    }
}
struct Guard<'a> {
    scope: Id,
    state: RefMut<'a, State>,
}
impl Store for Fixture {
    type Condition = Position;
    type Plan = Write;
    type Receipt = Attempt;
    type Guard<'a> = Guard<'a>;
    fn registration(&self) -> &Registration {
        &self.registration
    }
    fn scope(&self) -> Id {
        self.scope.get()
    }
    fn with_exclusive<R>(&self, f: impl FnOnce(&mut Guard<'_>) -> R) -> Result<R, StoreError> {
        self.entries.set(self.entries.get() + 1);
        Ok(f(&mut Guard {
            scope: self.scope(),
            state: self.state.try_borrow_mut().map_err(|_| StoreError::Busy)?,
        }))
    }
}
impl VerificationGuard for Guard<'_> {
    type Condition = Position;
    type Plan = Write;
    type Receipt = Attempt;
    fn select(&mut self) -> Result<Selection<Position>, StoreError> {
        let mut scope = self.scope;
        if self.state.fault == Fault::WrongScope {
            scope[0] ^= 1;
        }
        Ok(match &self.state.installed {
            None => Selection::absent(scope),
            Some(write) => Selection::present(
                scope,
                write.attempt.position(),
                write.attempt.vault_id(),
                write.attempt.parent(),
                write.bytes.clone(),
            ),
        })
    }
    fn prepare(
        &mut self,
        candidate: OpaqueCandidate,
        _: ExpectedCurrent,
    ) -> Result<(Write, Attempt), StoreError> {
        let mut proof = candidate.bind(Position::Snapshot(candidate.operation()));
        if self.state.fault == Fault::WrongTarget {
            proof.binding.fingerprint[0] ^= 1;
        }
        Ok((
            Write {
                attempt: proof.clone(),
                bytes: candidate.into_payload(),
            },
            proof,
        ))
    }
    fn publish(
        &mut self,
        write: Write,
        _: ExpectedCurrent,
        verify: &mut Verify<'_, Position>,
    ) -> Result<PublishReply<Attempt>, PublishError> {
        self.state.staged += 1;
        let selection = self.select().unwrap();
        match self.state.fault {
            Fault::Skip => {}
            Fault::Fail => assert!(verify(&Selection::absent([9; 16])).is_err()),
            Fault::Twice => {
                verify(&selection).unwrap();
                assert!(verify(&selection).is_err());
            }
            _ => {
                verify(&selection).unwrap();
            }
        }
        let receipt = write.attempt.clone();
        self.state.installed = Some(write);
        if self.state.fault == Fault::Lost {
            return Err(PublishError::Unknown);
        }
        Ok(PublishReply::Switched(receipt))
    }
    fn observe(&mut self, _: &Attempt) -> Result<Selection<Position>, StoreError> {
        self.state.observations += 1;
        self.select()
    }
}
mod common {
    use crate as json_vault;
    include!("../../tests/common/mod.rs");
}
fn client() -> Client {
    Client::new("synthetic-fixture".into()).unwrap()
}
fn view() -> View {
    Database::memory(common::catalog().unwrap(), common::rows().into())
        .unwrap()
        .view()
}
fn change(
    client: &Client,
    s: &Fixture,
    b: &VerifiedBase,
    v: &View,
) -> (Plan<Fixture>, Receipt<Fixture>) {
    let Prepared::Change { plan, receipt } =
        client.prepare(s, b, v.revision(), v, |_, _| true).unwrap()
    else {
        panic!()
    };
    (plan, receipt)
}
fn settle(client: &Client, s: &Fixture, p: &mut Retained<Fixture>) -> VerifiedResolution {
    client
        .resolve_and_verify(s, p, common::catalog().unwrap(), Limits::default())
        .unwrap()
}

#[test]
fn exact_target_does_not_replace_final_verification() {
    for fault in [
        Fault::Skip,
        Fault::Fail,
        Fault::Twice,
        Fault::Lost,
        Fault::None,
    ] {
        let c = client();
        let s = Fixture::default();
        let v = view();
        let b = c.trusted_absence(&s).unwrap();
        let (plan, r) = change(&c, &s, &b, &v);
        let target = r.target();
        let mut pending = c.retain_attempt(&s, r, &b, &v).unwrap();
        pending.mark_dispatch_possible().unwrap();
        s.state.borrow_mut().fault = fault;
        drop(c.publish(&s, plan, &mut pending));
        let other = client();
        other
            .open(&s, &target, common::catalog().unwrap(), Limits::default())
            .unwrap();
        let result = settle(&c, &s, &mut pending);
        if matches!(fault, Fault::Lost | Fault::None) {
            assert_eq!(result, VerifiedResolution::Confirmed);
            assert_eq!(pending.promote_submitted_once().unwrap(), target);
            assert!(pending.promote_submitted_once().is_err());
        } else {
            assert_eq!(result, VerifiedResolution::Unresolved);
            assert!(pending.promote_submitted_once().is_err());
            assert!(matches!(c.trusted_absence(&s), Err(ClientError::Busy)));
        }
        assert_eq!(s.state.borrow().staged, 1);
        assert_eq!(s.state.borrow().observations, 1);
    }
}

#[test]
fn independent_scope_target_and_operation() {
    let c = client();
    let s = Fixture::default();
    let v = view();
    let b = c.trusted_absence(&s).unwrap();
    s.state.borrow_mut().fault = Fault::WrongScope;
    assert!(matches!(c.trusted_absence(&s), Err(ClientError::Binding)));
    s.state.borrow_mut().fault = Fault::WrongTarget;
    assert!(matches!(
        c.prepare(&s, &b, v.revision(), &v, |_, _| true),
        Err(ClientError::Binding)
    ));
    s.state.borrow_mut().fault = Fault::None;
    let (plan, r) = change(&c, &s, &b, &v);
    let (wrong, _) = change(&c, &s, &b, &v);
    let mut pending = c.retain_attempt(&s, r, &b, &v).unwrap();
    pending.mark_dispatch_possible().unwrap();
    assert!(matches!(
        c.publish(&s, wrong, &mut pending),
        Err(ClientError::Binding)
    ));
    s.scope.set([4; 16]);
    assert!(matches!(
        c.publish(&s, plan, &mut pending),
        Err(ClientError::Binding)
    ));
    assert_eq!(settle(&c, &s, &mut pending), VerifiedResolution::Unresolved);
    assert_eq!(s.state.borrow().staged, 0);
}

fn genesis(c: &Client, s: &Fixture) -> Head {
    let b = c.trusted_absence(s).unwrap();
    let v = view();
    let (plan, r) = change(c, s, &b, &v);
    let mut pending = c.retain_attempt(s, r, &b, &v).unwrap();
    pending.mark_dispatch_possible().unwrap();
    drop(c.publish(s, plan, &mut pending));
    assert_eq!(settle(c, s, &mut pending), VerifiedResolution::Confirmed);
    pending.promote_submitted_once().unwrap()
}

#[test]
fn pin_precedes_approval() {
    let c = client();
    let s = Fixture::default();
    let a = genesis(&c, &s);
    let open = || {
        c.open(&s, &a, common::catalog().unwrap(), Limits::default())
            .unwrap()
    };
    let (db, b) = open();
    let (foreign, _) = open();
    let clean = db.view();
    let edit = |db: &Database| {
        let mut row = common::rows()[0].1.clone();
        row["stock"] = 12.into();
        db.apply(
            db.view().revision(),
            vec![crate::Edit::replace("books", "b1", row)],
        )
        .unwrap();
        db.view()
    };
    let changed = edit(&db);
    let never = |_: &str, _: &str| panic!("unexpected approval");
    for wrong in [foreign.view(), edit(&foreign)] {
        assert!(matches!(
            c.prepare(&s, &b, wrong.revision(), &wrong, never),
            Err(ClientError::Binding)
        ));
    }
    assert!(matches!(
        c.prepare(&s, &b, clean.revision(), &changed, never),
        Err(Stale)
    ));
    assert!(
        matches!(c.prepare(&s,&b,clean.revision(),&clean,never),Ok(Prepared::NoChange(v)) if v.dirty_keys().is_empty())
    );
    assert_eq!(db.view().revision(), changed.revision());
    assert_eq!(s.state.borrow().staged, 1);
}

#[test]
fn failed_replacement_keeps_the_pinned_submission() {
    for fault in [Fault::Skip, Fault::Fail, Fault::Twice] {
        let c = client();
        let s = Fixture::default();
        let a = genesis(&c, &s);
        let (db, b) = c
            .open(&s, &a, common::catalog().unwrap(), Limits::default())
            .unwrap();
        let mut row = common::rows()[0].1.clone();
        row["stock"] = 7.into();
        db.apply(
            db.view().revision(),
            vec![crate::Edit::replace("books", "b1", row)],
        )
        .unwrap();
        let v = db.view();
        let (plan, r) = change(&c, &s, &b, &v);
        let target = r.target();
        let mut p = c.retain_attempt(&s, r, &b, &v).unwrap();
        db.apply(
            v.revision(),
            vec![crate::Edit::replace(
                "books",
                "b1",
                common::rows()[0].1.clone(),
            )],
        )
        .unwrap();
        let later = db.view();
        p.mark_dispatch_possible().unwrap();
        s.state.borrow_mut().fault = fault;
        drop(c.publish(&s, plan, &mut p));
        client()
            .open(&s, &target, common::catalog().unwrap(), Limits::default())
            .unwrap();
        assert_eq!(settle(&c, &s, &mut p), VerifiedResolution::Unresolved);
        assert!(p.promote_submitted_once().is_err());
        assert_eq!(b.prior(), Some(&a));
        assert_eq!(db.view().revision(), later.revision());
        assert_ne!(v.revision(), later.revision());
        assert!(matches!(
            c.prepare(&s, &b, later.revision(), &later, |_, _| panic!()),
            Err(Busy)
        ));
        assert_eq!(s.state.borrow().staged, 2);
    }
}

#[test]
fn same_scope_cannot_redirect_an_attempt() {
    for redirect_publish in [true, false] {
        let c = client();
        let a = Fixture::default();
        let other = Fixture::default();
        assert_eq!(a.scope(), other.scope());
        let v = view();
        let b = c.trusted_absence(&a).unwrap();
        assert!(matches!(
            c.prepare(&other, &b, v.revision(), &v, |_, _| panic!()),
            Err(ClientError::Binding)
        ));
        let (_, foreign) = change(&c, &a, &b, &v);
        assert!(matches!(
            c.retain_attempt(&other, foreign, &b, &v),
            Err(ClientError::Binding)
        ));
        let (plan, r) = change(&c, &a, &b, &v);
        let mut p = c.retain_attempt(&a, r, &b, &v).unwrap();
        p.mark_dispatch_possible().unwrap();
        if redirect_publish {
            assert_eq!(c.publish(&other, plan, &mut p), Err(ClientError::Binding));
            assert_eq!(other.entries.get(), 0);
            continue;
        }
        c.publish(&a, plan, &mut p).unwrap();
        other.state.borrow_mut().installed = a.state.borrow().installed.clone();
        assert_eq!(settle(&c, &other, &mut p), VerifiedResolution::Unresolved);
        assert_eq!(other.entries.get(), 0);
        assert_eq!(settle(&c, &a, &mut p), VerifiedResolution::Confirmed);
        let head = p.promote_submitted_once().unwrap();
        let (db, base) = c
            .open(&other, &head, common::catalog().unwrap(), Limits::default())
            .unwrap();
        let pin = db.view();
        assert!(matches!(
            c.prepare(&a, &base, pin.revision(), &pin, |_, _| true),
            Err(ClientError::Binding)
        ));
        assert!(matches!(
            c.prepare(&other, &base, pin.revision(), &pin, |_, _| true),
            Ok(Prepared::NoChange(_))
        ));
    }
}

#[test]
fn session_requires_final_verification() {
    use crate::{SaveState, Session, Settlement};
    let store = Fixture::default();
    let mut c = client();
    let a = genesis(&c, &store);
    let mut s = Session::open_store(
        &store,
        &mut c,
        &a,
        common::catalog().unwrap(),
        Limits::default(),
    )
    .unwrap();
    let mut row = common::rows()[0].1.clone();
    row["stock"] = 7.into();
    s.apply(
        s.view().revision(),
        vec![crate::Edit::replace("books", "b1", row)],
    )
    .unwrap();
    let id = s
        .prepare_store_save(s.view().revision(), |_, _| true)
        .unwrap()
        .unwrap();
    let target = s.target(id.clone()).unwrap();
    store.state.borrow_mut().fault = Fault::Skip;
    let before = store.state.borrow().staged;
    drop(s.publish_once(id.clone()));
    client()
        .open(
            &store,
            &target,
            common::catalog().unwrap(),
            Limits::default(),
        )
        .unwrap();
    for _ in 0..2 {
        assert_eq!(s.resolve(id.clone()), Ok(Settlement::Unresolved));
        assert_eq!(s.status().save, SaveState::Pending(id.clone()));
        assert_eq!(s.confirmed_head(), a);
    }
    assert_eq!(store.state.borrow().staged, before + 1);
}
