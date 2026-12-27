//! Exercise the adapter sources with private access only in this test build.
use super::*;
use crate::store as facade;
use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf};
mod common {
    use crate as json_vault;
    include!("../../tests/common/mod.rs");
}
mod git {
    include!("../../crates/local-git/src/write.rs");
    pub(super) fn contender(s: &GitStore, path: &Path) -> GitStore {
        let mut other = GitStore::qualify(path, &s.name).unwrap();
        other.scope = s.scope;
        other
    }
    pub(super) fn bytes(write: &mut Write) -> &mut engine::BytePlan {
        &mut write.plan
    }
    pub(super) fn blob(s: &GitStore, path: &Path) -> std::path::PathBuf {
        let id = s.parent.load(&s.name).unwrap().1.members[3].to_string();
        path.join(&s.name)
            .join("objects")
            .join(&id[..2])
            .join(&id[2..])
    }
    pub(super) fn current(s: &GitStore) -> ObjectId {
        s.parent.current(&s.name).unwrap()
    }
}
mod memory {
    include!("../../crates/snapshot/src/write.rs");
    pub(super) fn stop() {
        STOP.set(true)
    }
    pub(super) fn contender(s: &SnapshotStore) -> SnapshotStore {
        SnapshotStore {
            scope: s.scope,
            registration: Registration::default(),
            current: s.current.clone(),
        }
    }
    pub(super) fn replace(write: &mut Write, manifest: bool) {
        let mut bytes = write.payload.manifest().to_vec();
        let mut files = write.payload.files().to_vec();
        if manifest {
            bytes[0] ^= 1;
        } else {
            files[0][0] ^= 1;
        }
        write.payload = Arc::new(Payload::from_parts(bytes, files).unwrap());
    }
    pub(super) fn pinned(write: &Write) -> Arc<Payload> {
        write.payload.clone()
    }
}
use git::GitStore;
use memory::SnapshotStore;
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
pub(crate) fn with_git(run: impl FnOnce(&GitStore)) {
    git_at(|s, _| run(s))
}
fn git_at(run: impl FnOnce(&GitStore, &std::path::Path)) {
    let path = std::env::temp_dir().join(format!(
        "store-{}",
        json_vault_git_engine::random().unwrap()
    ));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let scratch = Scratch(path);
    run(
        &GitStore::qualify(&scratch.0, "library.git").unwrap(),
        &scratch.0,
    )
}
pub(crate) fn with_snapshot(run: impl FnOnce(&SnapshotStore)) {
    run(&SnapshotStore::new().unwrap())
}
fn client() -> Client {
    Client::new("synthetic-store-only".to_owned()).unwrap()
}
fn schema() -> DbSchema {
    common::catalog().unwrap()
}
fn prepare<S: Store>(c: &Client, s: &S, b: &VerifiedBase, v: &View) -> (Plan<S>, Retained<S>) {
    let Prepared::Change { plan, receipt } = c.prepare(s, b, v.revision(), v, |_, _| true).unwrap()
    else {
        panic!()
    };
    let mut p = c.retain_attempt(s, receipt, b, v).unwrap();
    p.mark_dispatch_possible().unwrap();
    (plan, p)
}
fn settle<S: Store>(c: &Client, s: &S, p: &mut Retained<S>) -> VerifiedResolution {
    c.resolve_and_verify(s, p, schema(), Limits::default())
        .unwrap()
}
fn genesis<S: Store>(s: &S) -> Head {
    let c = client();
    let b = c.trusted_absence(s).unwrap();
    let v = Database::memory(schema(), common::rows().into())
        .unwrap()
        .view();
    let (plan, mut p) = prepare(&c, s, &b, &v);
    drop(c.publish(s, plan, &mut p));
    assert_eq!(settle(&c, s, &mut p), VerifiedResolution::Confirmed);
    p.promote_submitted_once().unwrap()
}
fn edit(db: &Database, stock: i64) -> View {
    let mut row = common::rows()[0].1.clone();
    row["stock"] = stock.into();
    db.apply(
        db.view().revision(),
        vec![crate::Edit::replace("books", "b1", row)],
    )
    .unwrap();
    db.view()
}
#[test]
fn snapshot_candidate_binding() {
    for manifest in [false, true] {
        with_snapshot(|s| {
            let a = genesis(s);
            let c = client();
            let (db, b) = c.open(s, &a, schema(), Limits::default()).unwrap();
            let pin = edit(&db, 12);
            let (mut plan, mut p) = prepare(&c, s, &b, &pin);
            let original = memory::pinned(&plan.raw);
            let proof = plan.raw.attempt().clone();
            memory::replace(&mut plan.raw, manifest);
            let replacement = memory::pinned(&plan.raw);
            assert_eq!(original.manifest() != replacement.manifest(), manifest);
            assert_eq!(original.files() == replacement.files(), manifest);
            assert!(plan.raw.attempt() == &proof);
            assert_eq!(c.publish(s, plan, &mut p), Err(ClientError::Unknown));
            client().open(s, &a, schema(), Limits::default()).unwrap();
            assert_eq!(settle(&c, s, &mut p), VerifiedResolution::Unresolved);
            assert!(p.promote_submitted_once().is_err());
            let writer = client();
            let (db, b) = writer.open(s, &a, schema(), Limits::default()).unwrap();
            let (plan, mut p) = prepare(&writer, s, &b, &edit(&db, 12));
            let original = memory::pinned(&plan.raw);
            writer.publish(s, plan, &mut p).unwrap();
            s.with_exclusive(|guard| {
                let Selection::Present(selected) = guard.select().unwrap() else {
                    panic!()
                };
                assert!(Arc::ptr_eq(&original, &selected.bytes));
            })
            .unwrap();
            assert_eq!(settle(&writer, s, &mut p), VerifiedResolution::Confirmed);
        });
    }
}

use Event::*;
use std::cell::RefCell;
use std::sync::mpsc::{self, SyncSender};
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Event {
    Prepare,
    Preflight,
    Dispatch,
    Staged,
    Final,
    Switch,
    Returned,
    Observe,
}
#[derive(Default)]
struct Trace {
    events: Vec<Event>,
    substitute: Option<(Event, Arc<Payload>)>,
    pause: Option<SyncSender<SyncSender<bool>>>,
}
thread_local! {static TRACE:RefCell<Trace>=RefCell::default();}
pub(super) fn event(e: Event) {
    TRACE.with_borrow_mut(|t| t.events.push(e))
}
pub(super) fn inspect<C: Copy>(e: Event, s: &Selection<C>) -> Selection<C> {
    event(e);
    TRACE.with_borrow(|t| {
        if let Some(channel) = &t.pause {
            let (tx, rx) = mpsc::sync_channel(0);
            channel.send(tx).unwrap();
            assert!(rx.recv().unwrap(), "contender entered during verification");
        }
        match s {
            Selection::TrustedAbsence(a) => Selection::absent(a.scope),
            Selection::Present(p) => {
                let bytes = match &t.substitute {
                    Some((when, bytes)) if *when == e => bytes,
                    _ => &p.bytes,
                };
                Selection::present(p.scope, p.condition, p.vault, p.parent, bytes.clone())
            }
        }
    })
}
fn trace<T>(
    expected: &[Event],
    substitute: Option<(Event, Arc<Payload>)>,
    run: impl FnOnce() -> T,
) -> T {
    TRACE.with_borrow_mut(|t| {
        t.events.clear();
        t.substitute = substitute;
    });
    let result = run();
    TRACE.with_borrow_mut(|t| {
        t.substitute = None;
        assert_eq!(t.events, expected);
    });
    result
}
fn payload<S: Store>(s: &S) -> Arc<Payload> {
    s.with_exclusive(|guard| match guard.select().unwrap() {
        Selection::Present(p) => p.bytes,
        _ => panic!(),
    })
    .unwrap()
}
fn stock(v: &View, n: i64) {
    assert!(v.collection("books").unwrap().get("b1").unwrap().unwrap()["stock"] == n)
}
fn open<S: Store>(c: &Client, s: &S, h: &Head) -> (Database, VerifiedBase) {
    c.open(s, h, schema(), Limits::default()).unwrap()
}
fn substitutions<S: Store + Sync>(s: &S, other: &S, git: bool) {
    use json_vault_git_engine::hooks::{self, Step};
    let a = genesis(s);
    let old = payload(s);
    let writer = client();
    let (db, base) = open(&writer, s, &a);
    let pin = edit(&db, 12);
    let (plan, mut pending) = prepare(&writer, s, &base, &pin);
    let b = plan.record.target.clone();
    let later = edit(&db, 13);
    drop(writer.publish(s, plan, &mut pending));
    let actual = payload(s);
    let mut files = actual.files().to_vec();
    let i = files
        .iter()
        .zip(old.files())
        .position(|(x, y)| x != y)
        .unwrap();
    files[i] = old.files()[i].clone();
    let damaged = Arc::new(Payload::from_parts(actual.manifest().to_vec(), files).unwrap());
    let alternate = Arc::new(Payload(
        base.opened
            .as_ref()
            .unwrap()
            .1
            .encode_view(&pin, a.successor(), |_, _| true)
            .unwrap()
            .unwrap()
            .into_files(),
    ));
    let mut own = b.clone();
    own.fingerprint = alternate.fingerprint();
    assert_ne!(own, b);
    let selected = Selection::present(
        own.scope,
        own.position,
        own.vault,
        own.parent,
        alternate.clone(),
    );
    stock(
        &writer
            .authenticate(&selected, &own, schema(), Limits::default())
            .unwrap()
            .into_view(),
        12,
    );
    for bytes in [&damaged, &alternate] {
        assert_eq!(
            trace(&[Observe], Some((Observe, bytes.clone())), || settle(
                &writer,
                s,
                &mut pending
            )),
            VerifiedResolution::Unresolved
        );
        assert!(pending.promote_submitted_once().is_err());
        for phase in [Prepare, Preflight, Final] {
            let c = client();
            let (db, basis) = open(&c, s, &b);
            let clean = db.view();
            let changed = edit(&db, 14);
            let _scope = hooks::scope();
            hooks::checkpoints(|step| {
                match step {
                    Step::First => event(Staged),
                    Step::After => event(Switch),
                    _ => {}
                };
                true
            });
            if phase == Prepare {
                let result = trace(&[Prepare], Some((phase, bytes.clone())), || {
                    c.prepare(s, &basis, clean.revision(), &clean, |_, _| panic!())
                });
                assert_eq!(result.err(), Some(ClientError::Damaged));
            } else {
                let (plan, mut p) = prepare(&c, s, &basis, &changed);
                let expected: &[Event] = match phase {
                    Preflight => &[Preflight],
                    _ if git => &[Preflight, Dispatch, Staged, Final],
                    _ => &[Preflight, Dispatch, Final],
                };
                let result = trace(expected, Some((phase, bytes.clone())), || {
                    c.publish(s, plan, &mut p)
                });
                assert_eq!(
                    result,
                    Err(if phase == Preflight {
                        ClientError::Damaged
                    } else {
                        ClientError::Unknown
                    })
                );
                assert!(p.promote_submitted_once().is_err());
            }
            stock(&open(&client(), s, &b).0.view(), 12);
            stock(&changed, 14);
        }
    }
    assert_eq!(
        settle(&writer, s, &mut pending),
        VerifiedResolution::Confirmed
    );
    assert_eq!(pending.promote_submitted_once().unwrap(), b);
    let c = client();
    let (db, basis) = open(&c, s, &b);
    let next = edit(&db, 14);
    let (plan, mut stopped) = prepare(&c, s, &basis, &next);
    let _scope = hooks::scope();
    if git {
        hooks::checkpoints(|step| !matches!(step, Step::Before));
    } else {
        memory::stop();
    }
    assert_eq!(
        trace(&[Preflight, Dispatch, Final], None, || c.publish(
            s,
            plan,
            &mut stopped
        )),
        Err(ClientError::Unknown)
    );
    for bytes in [damaged, alternate] {
        assert_eq!(
            trace(&[Observe], Some((Observe, bytes)), || settle(
                &c,
                s,
                &mut stopped
            )),
            VerifiedResolution::Unresolved
        );
        assert!(stopped.promote_submitted_once().is_err());
        assert!(matches!(
            c.prepare(s, &basis, next.revision(), &next, |_, _| true),
            Err(ClientError::Busy)
        ));
    }
    assert_eq!(
        contend(other, &b, &[Observe], false, || settle(&c, s, &mut stopped)),
        VerifiedResolution::Unchanged
    );
    assert_eq!(stopped.promote_submitted_once(), Err(ClientError::Binding));
    stock(&open(&client(), other, &b).0.view(), 12);
    assert!(!c.pending.load(Ordering::Acquire));
    stock(&open(&client(), s, &b).0.view(), 12);
    stock(&next, 14);
    stock(&pin, 12);
    stock(&later, 13);
}
#[test]
fn actual_current_git() {
    git_at(|s, path| substitutions(s, &git::contender(s, path), true))
}
#[test]
fn actual_current_snapshot() {
    with_snapshot(|s| substitutions(s, &memory::contender(s), false))
}

thread_local! {static POINTERS:RefCell<Vec<usize>>=const{RefCell::new(Vec::new())};}
pub(super) fn preparing(bytes: &Payload) {
    POINTERS.replace(
        bytes
            .files()
            .iter()
            .map(Vec::as_ptr)
            .chain([bytes.manifest().as_ptr()])
            .map(|p| p as usize)
            .collect(),
    );
}
#[test]
fn git_candidate_binding() {
    use json_vault_git_engine::hooks;
    for manifest in [false, true] {
        with_git(|s| {
            let a = genesis(s);
            let reference = git::current(s);
            let c = client();
            let (db, b) = open(&c, s, &a);
            let (mut plan, mut pending) = prepare(&c, s, &b, &edit(&db, 12));
            let proof = plan.raw.attempt().clone();
            let bytes = git::bytes(&mut plan.raw);
            let commit = bytes.evidence().commit;
            assert!(proof.position() == Position::Commit(commit.as_bytes().try_into().unwrap()));
            assert_eq!(
                bytes
                    .bound_blobs()
                    .map(|b| b.as_ptr() as usize)
                    .collect::<Vec<_>>(),
                POINTERS.take()
            );
            let before = bytes.bound_blobs().map(<[u8]>::to_vec).collect::<Vec<_>>();
            bytes.alter_bound_blob(manifest);
            let changes = bytes
                .bound_blobs()
                .zip(&before)
                .enumerate()
                .filter_map(|(i, (x, y))| (x != y).then_some(i))
                .collect::<Vec<_>>();
            assert_eq!(changes, [if manifest { before.len() - 1 } else { 0 }]);
            assert_eq!(bytes.evidence().commit, commit);
            assert!(plan.raw.attempt() == &proof);
            let _scope = hooks::scope();
            hooks::on_switch(|_| panic!("reached ref replacement"));
            assert_eq!(
                trace(&[Preflight, Dispatch], None, || c.publish(
                    s,
                    plan,
                    &mut pending
                )),
                Err(ClientError::Unknown)
            );
            assert_eq!(git::current(s), reference);
            stock(&open(&client(), s, &a).0.view(), 3);
            assert_eq!(settle(&c, s, &mut pending), VerifiedResolution::Unresolved);
            assert!(pending.promote_submitted_once().is_err());
        });
    }
}

// A second handle tries the same edit at each selected package and again
// after release. Each response is synchronous, without timing assumptions.
fn contend<S: Store + Sync, T>(
    other: &S,
    head: &Head,
    events: &[Event],
    changed: bool,
    action: impl FnOnce() -> T,
) -> T {
    let count = events
        .iter()
        .filter(|e| matches!(e, Prepare | Preflight | Final | Observe))
        .count();
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel::<SyncSender<bool>>(0);
        let (ready, start) = mpsc::sync_channel(0);
        let worker = scope.spawn(move || {
            let c = client();
            let (db, b) = open(&c, other, head);
            let v = edit(&db, 42);
            ready.send(()).unwrap();
            let attempt = || c.prepare(other, &b, v.revision(), &v, |_, _| true);
            for _ in 0..count {
                let reply = rx.recv().unwrap();
                reply
                    .send(matches!(attempt(), Err(ClientError::Busy)))
                    .unwrap();
            }
            assert!(rx.recv().is_err());
            match attempt() {
                Ok(Prepared::Change { .. }) => assert!(!changed),
                Err(ClientError::Conflict) => assert!(changed),
                _ => panic!("contender did not recheck current"),
            }
            stock(&v, 42);
        });
        struct Release;
        impl Drop for Release {
            fn drop(&mut self) {
                TRACE.with_borrow_mut(|t| t.pause = None);
            }
        }
        // Complete the contender's initial authenticated read before taking exclusion.
        start.recv().unwrap();
        let release = Release;
        TRACE.with_borrow_mut(|t| t.pause = Some(tx));
        let result = trace(events, None, action);
        drop(release);
        worker.join().unwrap();
        result
    })
}
fn exclusion<S: Store + Sync>(s: &S, other: &S, git: bool) {
    use json_vault_git_engine::hooks::{self, Step};
    let a = genesis(s);
    let c = client();
    let (db, base) = open(&c, s, &a);
    let clean = db.view();
    contend(other, &a, &[Prepare], false, || {
        assert!(matches!(
            c.prepare(s, &base, clean.revision(), &clean, |_, _| panic!()),
            Ok(Prepared::NoChange(_))
        ))
    });
    let pin = edit(&db, 12);
    let (plan, mut p) = prepare(&c, s, &base, &pin);
    let b = plan.record.target.clone();
    let _scope = hooks::scope();
    hooks::checkpoints(|step| {
        match step {
            Step::First => event(Staged),
            Step::After => event(Switch),
            _ => {}
        };
        true
    });
    let order: &[Event] = if git {
        &[Preflight, Dispatch, Staged, Final, Switch, Returned]
    } else {
        &[Preflight, Dispatch, Final, Returned]
    };
    contend(other, &a, order, true, || drop(c.publish(s, plan, &mut p)));
    assert_eq!(
        contend(other, &b, &[Observe], false, || settle(&c, s, &mut p)),
        VerifiedResolution::Confirmed
    );
    assert_eq!(p.promote_submitted_once().unwrap(), b);
    stock(&open(&client(), s, &b).0.view(), 12);
    stock(&open(&client(), other, &b).0.view(), 12);
}
#[test]
fn exclusion_git() {
    git_at(|s, path| exclusion(s, &git::contender(s, path), true))
}
#[test]
fn exclusion_snapshot() {
    with_snapshot(|s| exclusion(s, &memory::contender(s), false))
}

#[test]
fn physical_git_damage() {
    git_at(|s, path| {
        let a = genesis(s);
        let reference = git::current(s);
        let c = client();
        let (db, b) = open(&c, s, &a);
        let clean = db.view();
        let edit = edit(&db, 12);
        let (plan, mut p) = prepare(&c, s, &b, &edit);
        let object = git::blob(s, path);
        let original = fs::read(&object).unwrap();
        let mut damaged = original.clone();
        damaged[0] ^= 1;
        fs::write(&object, damaged).unwrap();
        let _scope = json_vault_git_engine::hooks::scope();
        assert_eq!(
            client().open(s, &a, schema(), Limits::default()).err(),
            Some(ClientError::Damaged)
        );
        assert_eq!(
            trace(&[], None, || c.publish(s, plan, &mut p)),
            Err(ClientError::Damaged)
        );
        assert_eq!(
            c.prepare(s, &b, clean.revision(), &clean, |_, _| panic!())
                .err(),
            Some(ClientError::Damaged)
        );
        assert_eq!(json_vault_git_engine::hooks::writes(), 0);
        assert_eq!(git::current(s), reference);
        fs::write(object, original).unwrap();
        stock(&open(&client(), s, &a).0.view(), 3);
        stock(&edit, 12);
    });
}

fn retention<S: Store>(s: &S) {
    let a = genesis(s);
    let c = client();
    let (db, b) = open(&c, s, &a);
    let earlier = edit(&db, 12);
    let undone = edit(&db, 3);
    let pin = edit(&db, 12);
    assert!(pin.revision() != earlier.revision());
    let change = || {
        let Prepared::Change { plan, receipt } =
            c.prepare(s, &b, pin.revision(), &pin, |_, _| true).unwrap()
        else {
            panic!()
        };
        (plan, receipt)
    };
    let _scope = json_vault_git_engine::hooks::scope();
    for wrong in [&earlier, &undone] {
        let (_, receipt) = change();
        trace(&[], None, || {
            assert!(matches!(
                c.retain_attempt(s, receipt, &b, wrong),
                Err(ClientError::Binding)
            ))
        });
        stock(&open(&client(), s, &a).0.view(), 3);
    }
    let (other, _) = change();
    let (plan, mut p) = prepare(&c, s, &b, &pin);
    assert_ne!(
        other.record.attempt.binding.operation,
        plan.record.attempt.binding.operation
    );
    assert_eq!(
        trace(&[], None, || c.publish(s, other, &mut p)),
        Err(ClientError::Binding)
    );
    assert_eq!(json_vault_git_engine::hooks::writes(), 0);
    stock(&open(&client(), s, &a).0.view(), 3);
    c.publish(s, plan, &mut p).unwrap();
    assert_eq!(settle(&c, s, &mut p), VerifiedResolution::Confirmed);
    stock(
        &open(&client(), s, &p.promote_submitted_once().unwrap())
            .0
            .view(),
        12,
    );
}
#[test]
fn retained_submission() {
    with_git(retention);
    with_snapshot(retention);
}
mod registration;
pub(super) mod session;
