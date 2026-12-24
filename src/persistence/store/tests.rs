use super::*;
use crate as json_vault;
mod common {
    use super::json_vault;
    include!("../../../tests/common/mod.rs");
}
fn schema() -> DbSchema {
    common::catalog().unwrap()
}
fn db() -> Database {
    Database::memory(schema(), common::rows().into()).unwrap()
}
fn password() -> String {
    "trial-password".into()
}
fn approve(_: &str, _: &str) -> bool {
    true
}

#[test]
fn retained_evidence_is_independent() {
    with_snapshot(evidence);
    with_git(evidence);
}
fn evidence<S: Store>(s: &S) {
    let view = db().view();
    let plan = create(s, &view, password(), approve).unwrap();
    let id = plan.vault_id();
    plan.check_submission(s, id, &schema(), None, &view)
        .unwrap();
    let pending = plan.receipt();
    let head = plan.publish().unwrap();
    let settle = |r: &Receipt, p| resolve(s, r, password(), schema(), Limits::default(), p);
    assert!(matches!(
        settle(&pending, Publisher::Unknown),
        Ok(Resolution::Unresolved)
    ));
    for swap in 0..3 {
        let mut wrong = pending.clone();
        match swap {
            0 => wrong.returned.revision = db().view().revision(),
            1 => wrong.returned.evidence.operation[0] ^= 1,
            _ => wrong.returned.evidence.target.fingerprint[0] ^= 1,
        }
        assert!(matches!(settle(&wrong, Publisher::Stopped), Err(Damaged)));
    }
    assert!(matches!(settle(&pending,Publisher::Stopped),Ok(Resolution::Confirmed(h)) if h==head));
}

#[test]
fn actual_write_must_match_submission() {
    with_git(swap_write);
    with_snapshot(swap_write);
}
fn swap_write<S: Store>(s: &S) {
    let view = db().view();
    let genesis = create(s, &view, password(), approve).unwrap();
    let id = genesis.vault_id();
    genesis
        .check_submission(s, id, &schema(), None, &view)
        .unwrap();
    let a = genesis.publish().unwrap();
    let (db, base) = open(s, &a, password(), schema(), Limits::default()).unwrap();
    let mut book = common::rows()[0].1.clone();
    book["stock"] = 9.into();
    db.apply(
        db.view().revision(),
        vec![crate::Edit::replace("books", "b1", book.clone())],
    )
    .unwrap();
    let submitted = db.view();
    let prepare = || {
        base.prepare_save(submitted.revision(), approve)
            .unwrap()
            .unwrap()
    };
    let baseline = control::counts(s);
    assert_eq!(baseline, (1, 1));
    let unchanged = || {
        assert_eq!(control::counts(s), baseline);
        open(s, &a, password(), schema(), Limits::default()).unwrap();
        assert_eq!(db.view().revision(), submitted.revision());
        assert_eq!(
            db.collection("books").unwrap().get("b1").unwrap().as_ref(),
            Some(&book)
        );
    };
    let other = prepare().receipt().returned.evidence.proof;
    control::CHANGE.set(Some(Box::new(move |proof| match proof {
        Proof::Attempt(id) => id[0] ^= 1,
        Proof::Encoded(_) => {
            assert!(*proof != other);
            *proof = other;
        }
    })));
    assert!(matches!(
        base.prepare_save(submitted.revision(), approve),
        Err(Damaged)
    ));
    assert!(control::CHANGE.take().is_none());
    unchanged();
    for after in [false, true] {
        let mut plan = prepare();
        let mut alternate = prepare();
        assert!(plan.receipt().target() != alternate.receipt().target());
        if after {
            plan.check_submission(s, id, &schema(), Some(&a), &submitted)
                .unwrap();
        }
        std::mem::swap(&mut plan.write, &mut alternate.write);
        if !after {
            assert!(
                plan.check_submission(s, id, &schema(), Some(&a), &submitted)
                    .is_err()
            );
        }
        assert!(matches!(plan.publish(), Err(PublishError::Rejected(_))));
        unchanged();
    }
}

fn genesis<S: Store>(s: &S) -> Head {
    let v = db().view();
    let plan = create(s, &v, password(), approve).unwrap();
    plan.check_submission(s, plan.vault_id(), &schema(), None, &v)
        .unwrap();
    plan.publish().unwrap()
}
fn load<'a, S: Store>(s: &'a S, head: &Head) -> (Database, Base<'a, S>) {
    open(s, head, password(), schema(), Limits::default()).unwrap()
}
fn change(db: &Database, stock: i64) -> View {
    let mut book = common::rows()[0].1.clone();
    book["stock"] = stock.into();
    db.apply(
        db.view().revision(),
        vec![crate::Edit::replace("books", "b1", book)],
    )
    .unwrap();
    db.view()
}
fn save<'a, S: Store>(base: &'a Base<'_, S>, v: &View) -> Plan<'a, S> {
    let p = base.prepare_save(v.revision(), approve).unwrap().unwrap();
    p.check_submission(
        base.store,
        base.head.identity.vault,
        &schema(),
        Some(&base.head),
        v,
    )
    .unwrap();
    p
}
#[test]
fn competing_publishers() {
    with_snapshot(contend);
    with_git(contend);
}
fn contend<S: Store>(s: &S) {
    let v = db().view();
    let new = || {
        let p = create(s, &v, password(), approve).unwrap();
        p.check_submission(s, p.vault_id(), &schema(), None, &v)
            .unwrap();
        p
    };
    let first = new();
    let busy = new();
    let late = new();
    let a = first.receipt().target();
    control::finish_under_contention(first, || {
        assert_eq!(control::counts(s), (1, 0));
        assert!(matches!(busy.publish(), Err(PublishError::Rejected(Busy))));
        assert_eq!(control::counts(s), (1, 0));
    });
    assert!(matches!(
        late.publish(),
        Err(PublishError::Rejected(Conflict))
    ));
    assert_eq!(control::counts(s), (1, 1));
    let (winner, base) = load(s, &a);
    let (loser, other) = load(s, &a);
    let draft = change(&loser, 11);
    let busy = save(&other, &draft);
    let late = save(&other, &draft);
    let submitted = change(&winner, 8);
    let plan = save(&base, &submitted);
    let pending = plan.receipt();
    let b = pending.target();
    control::finish_under_contention(plan, || {
        assert_eq!(control::counts(s), (2, 1));
        assert!(matches!(busy.publish(), Err(PublishError::Rejected(Busy))));
        assert!(matches!(
            resolve(
                s,
                &pending,
                password(),
                schema(),
                Limits::default(),
                Publisher::Unknown
            ),
            Ok(Resolution::Unresolved)
        ));
        assert_eq!(control::counts(s), (2, 1));
    });
    let exact = control::image(s).unwrap();
    assert!(matches!(
        late.publish(),
        Err(PublishError::Rejected(Conflict))
    ));
    assert_eq!(control::image(s).unwrap(), exact);
    assert_eq!(loser.view().revision(), draft.revision());
    let inverse = change(&loser, 3);
    assert!(matches!(
        other.prepare_save(inverse.revision(), |_, _| panic!("inverse")),
        Err(Conflict)
    ));
    assert_eq!(control::counts(s), (2, 2));
    let (winner, base) = load(s, &b);
    let c = save(&base, &change(&winner, 12)).publish().unwrap();
    assert!(matches!(
        resolve(
            s,
            &pending,
            password(),
            schema(),
            Limits::default(),
            Publisher::Stopped
        ),
        Ok(Resolution::Unresolved)
    ));
    load(s, &c);
    assert_eq!(control::counts(s), (3, 3));
}

#[test]
fn unsafe_storage_stays_readable() {
    for safety in [snapshot::Safety::NoSwitch, snapshot::Safety::NoExclusion] {
        with_snapshot(|s| {
            let a = genesis(s);
            let bytes = control::image(s).unwrap();
            let (db, base) = load(s, &a);
            let draft = change(&db, 7);
            let plan = save(&base, &draft);
            let (clean, reader) = load(s, &a);
            let (undo, reverted) = load(s, &a);
            change(&undo, 7);
            let inverse = change(&undo, 3);
            s.set_safety(safety);
            assert!(matches!(
                open(s, &a, password(), schema(), Limits::default()),
                Err(UnsupportedStorage)
            ));
            for (base, revision) in [
                (&reader, clean.view().revision()),
                (&reverted, inverse.revision()),
            ] {
                assert!(matches!(
                    base.prepare_save(revision, approve),
                    Err(UnsupportedStorage)
                ));
            }
            assert!(matches!(
                plan.publish(),
                Err(PublishError::Rejected(UnsupportedStorage))
            ));
            assert!(matches!(
                base.prepare_save(draft.revision(), approve),
                Err(UnsupportedStorage)
            ));
            let inspected = inspect(s, &a, password(), schema(), Limits::default()).unwrap();
            assert_eq!(
                inspected.collection("books").unwrap().get("b1").unwrap(),
                Some(common::rows()[0].1.clone())
            );
            assert_eq!(control::image(s).unwrap(), bytes);
            assert_eq!(control::counts(s), (1, 1));
            assert_eq!(db.view().revision(), draft.revision());
        });
    }
}

#[test]
fn mixed_packages_fail_before_delivery() {
    with_snapshot(|s| {
        let a = genesis(s);
        let original = control::image(s).unwrap().unwrap();
        let (db, base) = load(s, &a);
        let draft = change(&db, 7);
        let plan = save(&base, &draft);
        let receipt = plan.receipt();
        let b = plan.publish().unwrap();
        let valid = control::image(s).unwrap().unwrap();
        let (clean, reader) = load(s, &b);
        let (editor, writer) = load(s, &b);
        let v = change(&editor, 19);
        let replacement = save(&writer, &v);
        let next = replacement.receipt();
        drop(replacement);
        for fault in 0..6 {
            let mut wrong = valid.clone();
            let mut blobs = valid.files().to_vec();
            match fault {
                0 => wrong.parent = None,
                1 => blobs[1] = original.files()[1].clone(),
                2 => {
                    blobs.pop();
                }
                3 => blobs[1] = blobs[0].clone(),
                4 => blobs.swap(0, 1),
                _ => blobs[0][0] ^= 1,
            }
            wrong.files = Arc::new(MemoryFiles {
                manifest: valid.manifest().to_vec(),
                blobs,
            });
            assert_ne!(valid, wrong);
            let write = save(&writer, &v);
            control::substitute(s, &wrong);
            assert!(open(s, &b, password(), schema(), Limits::default()).is_err());
            assert!(
                reader
                    .prepare_save(clean.view().revision(), approve)
                    .is_err()
            );
            assert!(matches!(write.publish(), Err(PublishError::Rejected(_))));
            for proof in [&receipt, &next] {
                assert!(
                    resolve(
                        s,
                        proof,
                        password(),
                        schema(),
                        Limits::default(),
                        Publisher::Stopped
                    )
                    .is_err()
                );
            }
            assert_eq!(control::counts(s), (2, 2));
            assert_eq!(control::image(s).unwrap(), Some(wrong));
            control::substitute(s, &valid);
        }
        load(s, &b);
        assert_eq!(editor.view().revision(), v.revision());
    });
}

// A surviving caller may lose the response, but never replaces the checked
// record with one supplied by a worker. Only matching evidence can settle it.
struct Supervisor<'a, S> {
    store: &'a S,
    vault: Id,
    confirmed: Option<Head>,
    pending: Option<(Receipt, View, Image)>,
}
impl<S: Store> Supervisor<'_, S> {
    fn submit<'p, T>(
        &mut self,
        plan: Plan<'p, S>,
        submitted: &View,
        dispatch: impl FnOnce(Plan<'p, S>) -> T,
    ) -> Result<T> {
        if self.pending.is_some() {
            return Err(Busy);
        }
        plan.check_submission(
            self.store,
            self.vault,
            &schema(),
            self.confirmed.as_ref(),
            submitted,
        )?;
        self.pending = Some((
            plan.receipt(),
            View(submitted.0.clone()),
            plan.image.clone(),
        ));
        Ok(dispatch(plan))
    }
    fn settle(&mut self, reply: &Receipt, publisher: Publisher) -> Result<Resolution> {
        let (receipt, view, image) = self.pending.as_ref().ok_or(Binding)?;
        if image.fingerprint() != receipt.target().fingerprint
            || receipt.checked()? != reply.checked()?
            || view.revision() != receipt.checked()?.revision
        {
            return Err(Damaged);
        }
        let result = resolve(
            self.store,
            receipt,
            password(),
            schema(),
            Limits::default(),
            publisher,
        )?;
        match &result {
            Resolution::Confirmed(head) => self.confirmed = Some(head.clone()),
            Resolution::Unchanged => {}
            Resolution::Unresolved => return Ok(result),
        }
        self.pending = None;
        Ok(result)
    }
}
#[test]
fn pending_blocks_retry() {
    with_git(lost);
    with_snapshot(lost);
}
fn lost<S: Store>(s: &S) {
    let view = db().view();
    let make = || create(s, &view, password(), approve).unwrap();
    let plan = make();
    let mut supervisor = Supervisor {
        store: s,
        vault: plan.vault_id(),
        confirmed: None,
        pending: None,
    };
    let pending = plan.receipt();
    supervisor
        .submit(plan, &view, |p| {
            control::interrupt(p, control::Phase::Before)
        })
        .unwrap();

    assert!(matches!(
        supervisor.settle(&pending, Publisher::Unknown),
        Ok(Resolution::Unresolved)
    ));
    assert_eq!(
        supervisor.submit(make(), &view, |_| panic!("pending create")),
        Err(Busy)
    );
    assert!(matches!(
        supervisor.settle(&pending, Publisher::Stopped),
        Ok(Resolution::Unchanged)
    ));
    assert!(control::image(s).unwrap().is_none());
    let next = make();
    supervisor.vault = next.vault_id();
    let receipt = next.receipt();
    let a = supervisor
        .submit(next, &view, |p| p.publish().unwrap())
        .unwrap();
    assert!(
        matches!(supervisor.settle(&receipt,Publisher::Stopped),Ok(Resolution::Confirmed(h)) if h==a)
    );
    let (editor, base) = load(s, &a);
    let v = change(&editor, 7);
    let plan = save(&base, &v);
    let prior = control::image(s).unwrap();
    let before = plan.receipt();
    supervisor
        .submit(plan, &v, |p| control::interrupt(p, control::Phase::Before))
        .unwrap();
    let counts = control::counts(s);
    let mut dispatched = 0;
    let (other, alt) = load(s, &a);
    let distinct = change(&other, 11);
    let retry = save(&alt, &distinct);
    let result = supervisor.submit(retry, &distinct, |p| {
        dispatched += 1;
        p.publish().unwrap();
    });
    assert_eq!(dispatched, 0);
    assert_eq!(result, Err(Busy));
    assert_eq!(control::counts(s), counts);
    assert_eq!(control::image(s).unwrap(), prior);
    assert!(matches!(
        supervisor.settle(&before, Publisher::Stopped),
        Ok(Resolution::Unchanged)
    ));
    assert!(supervisor.confirmed.as_ref() == Some(&a));
    let plan = save(&base, &v);
    let retry = save(&base, &v);
    let exact = plan.receipt();
    let later = change(&editor, 3);
    supervisor
        .submit(plan, &v, |p| control::interrupt(p, control::Phase::After))
        .unwrap();
    assert!(matches!(
        supervisor.settle(&retry.receipt(), Publisher::Stopped),
        Err(Damaged)
    ));
    assert_eq!(
        supervisor.submit(retry, &v, |_| panic!("pending save")),
        Err(Busy)
    );
    assert!(supervisor.confirmed.as_ref() == Some(&a));
    assert!(
        matches!(supervisor.settle(&exact,Publisher::Stopped),Ok(Resolution::Confirmed(h)) if h==exact.target())
    );
    assert!(matches!(
        supervisor.settle(&exact, Publisher::Stopped),
        Err(Binding)
    ));
    assert_eq!(editor.view().revision(), later.revision());
    assert_eq!(control::counts(s), (4, 2));
}

impl Supervisor<'_, snapshot::Snapshot> {
    fn restore(&self, backup: Arc<snapshot::Package>) -> Result<snapshot::Snapshot> {
        if self.pending.is_some() {
            return Err(Busy);
        }
        Ok(self.store.restore(backup))
    }
}

#[test]
fn retired_generation_blocks_delayed_work() {
    with_snapshot(|s| {
        let a = genesis(s);
        let backup = s.backup();
        let original = control::image(s).unwrap();
        let (editor, base) = load(s, &a);
        let submitted = change(&editor, 7);
        let delayed = save(&base, &submitted);
        let plan = save(&base, &submitted);
        let receipt = plan.receipt();
        let frozen = plan.image.clone();
        let mut owner = Supervisor {
            store: s,
            vault: a.identity.vault,
            confirmed: Some(a.clone()),
            pending: None,
        };
        let duplicate = plan.write.duplicate();
        let later = change(&editor, 3);
        let b = owner
            .submit(plan, &submitted, |p| p.publish().unwrap())
            .unwrap();
        load(s, &b);
        assert!(matches!(owner.restore(backup.clone()), Err(Busy)));

        // An offline replacement bypasses the supervisor.
        let fresh = s.restore(backup);
        assert_ne!(fresh.scope(), s.scope());
        assert_eq!(control::image(&fresh).unwrap(), original);
        assert!(fresh.select().unwrap().unwrap().condition == a.condition);
        for old in [s, &fresh] {
            assert!(matches!(
                open(old, &a, password(), schema(), Limits::default()),
                Err(Binding)
            ));
        }
        assert!(matches!(
            delayed.publish(),
            Err(PublishError::Rejected(Binding))
        ));
        assert_eq!(
            fresh.publish(duplicate, |_| panic!("retired request")),
            Err(PublishError::Rejected(Binding))
        );
        assert!(matches!(
            owner.settle(&receipt, Publisher::Stopped),
            Ok(Resolution::Unresolved)
        ));
        assert!(owner.confirmed.as_ref() == Some(&a));
        let (_, view, image) = owner.pending.unwrap();
        assert_eq!(view.revision(), submitted.revision());
        assert_eq!(image, frozen);
        assert_eq!(editor.view().revision(), later.revision());
        assert_eq!(control::image(&fresh).unwrap(), original);
        assert_eq!(control::counts(&fresh), (2, 2));
    });
}

#[test]
fn package_admission() {
    with_snapshot(|s| {
        let a = genesis(s);
        let backup = s.backup();
        for error in [Unsupported, Binding, LimitExceeded] {
            let mut bad = (*backup).clone();
            match error {
                Unsupported => bad.profile = json_vault_storage::Profile::Plain1,
                Binding => bad.vault[0] ^= 1,
                _ => {
                    bad.image.files = Arc::new(MemoryFiles {
                        manifest: vec![0; json_vault_storage::MANIFEST + 1],
                        blobs: bad.image.files.blobs.clone(),
                    })
                }
            }
            s.replace(Arc::new(bad));
            assert!(matches!(open(s,&a,password(),schema(),Limits::default()),Err(e) if e==error));
            s.replace(backup.clone());
        }
        load(s, &a);
        assert_eq!(control::counts(s), (1, 1));
    });
}

// Exercise the store's own checks independently of the client's approval.
#[test]
fn conditional_switch() {
    with_snapshot(|s| {
        let a = genesis(s);
        let original = control::image(s).unwrap();
        let (editor, base) = load(s, &a);
        let v = change(&editor, 7);
        let mut stale = save(&base, &v).write;
        let Some(Condition::Attempt(id)) = &mut stale.expected else {
            unreachable!()
        };
        id[0] ^= 1;
        assert_eq!(
            s.publish(stale, |current| current.compare(&a)),
            Err(PublishError::Rejected(Conflict))
        );
        let mut wrong = save(&base, &v).write;
        wrong.package.image.parent.as_mut().unwrap()[0] ^= 1;
        assert_eq!(
            s.publish(wrong, |current| current.compare(&a)),
            Err(PublishError::Rejected(Damaged))
        );
        assert_eq!(control::counts(s), (1, 1));
        assert_eq!(control::image(s).unwrap(), original);
    });
}

#[test]
fn settlement_needs_exclusion() {
    use control::Phase::{After, Before};
    use snapshot::Safety::{Conditional, NoExclusion, NoSwitch};
    for phase in [Before, After] {
        for mode in [NoExclusion, NoSwitch] {
            with_snapshot(|s| {
                let a = genesis(s);
                let (editor, base) = load(s, &a);
                let draft = change(&editor, 8);
                let plan = save(&base, &draft);
                let receipt = plan.receipt();
                let mut owner = Supervisor {
                    store: s,
                    vault: a.identity.vault,
                    confirmed: Some(a.clone()),
                    pending: None,
                };
                owner
                    .submit(plan, &draft, |p| control::interrupt(p, phase))
                    .unwrap();
                let bytes = control::image(s).unwrap();
                let counts = control::counts(s);
                s.set_safety(mode);
                if mode == NoExclusion {
                    assert!(matches!(
                        owner.settle(&receipt, Publisher::Stopped),
                        Err(UnsupportedStorage)
                    ));
                    assert!(owner.pending.is_some());
                    assert!(owner.confirmed.as_ref() == Some(&a));
                    s.set_safety(Conditional);
                }
                let outcome = owner.settle(&receipt, Publisher::Stopped).unwrap();
                if phase == Before {
                    assert!(matches!(outcome, Resolution::Unchanged));
                    assert!(owner.confirmed.as_ref() == Some(&a));
                } else {
                    assert!(matches!(outcome,Resolution::Confirmed(h) if h==receipt.target()));
                    assert!(owner.confirmed == Some(receipt.target()));
                }
                assert!(owner.pending.is_none());
                if mode == NoSwitch {
                    let head = owner.confirmed.as_ref().unwrap();
                    inspect(s, head, password(), schema(), Limits::default()).unwrap();
                    assert!(matches!(
                        open(s, head, password(), schema(), Limits::default()),
                        Err(UnsupportedStorage)
                    ));
                    assert!(matches!(
                        base.prepare_save(draft.revision(), approve),
                        Err(UnsupportedStorage)
                    ));
                }
                assert_eq!(control::image(s).unwrap(), bytes);
                assert_eq!(control::counts(s), counts);
                assert_eq!(editor.view().revision(), draft.revision());
            });
        }
    }
}
