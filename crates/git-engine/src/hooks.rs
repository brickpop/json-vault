//! Test instrumentation for the actual host engine, scoped to the calling thread.
use super::*;
use std::{cell::RefCell, fs::File, os::unix::fs::MetadataExt};

type Action = Box<dyn FnOnce()>;
#[derive(Default)]
struct State {
    requests: Vec<ObjectId>,
    syncs: Vec<u64>,
    file_syncs: Vec<u64>,
    fail: usize,
    writes: usize,
    entries: usize,
    mutations: usize,
    publications: usize,
    checkpoint: Option<Box<dyn Fn(Step) -> bool>>,
    observer: Option<fn(&str, &[u8])>,
    pin: Option<Action>,
    before: Option<Action>,
    after: Option<Action>,
}
thread_local! {
    static ACTIVE: RefCell<Option<State>> = const { RefCell::new(None) };
}
#[must_use]
pub struct Scope(Option<State>);
pub fn scope() -> Scope {
    Scope(ACTIVE.replace(Some(State::default())))
}
impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.replace(self.0.take());
    }
}
fn with<T: Default>(action: impl FnOnce(&mut State) -> T) -> T {
    ACTIVE.with_borrow_mut(|s| s.as_mut().map(action).unwrap_or_default())
}
pub fn requests() -> Vec<ObjectId> {
    with(|s| std::mem::take(&mut s.requests))
}
pub fn syncs() -> Vec<u64> {
    with(|s| std::mem::take(&mut s.syncs))
}
pub fn file_syncs() -> Vec<u64> {
    with(|s| std::mem::take(&mut s.file_syncs))
}
pub fn inject(n: usize) {
    with(|s| {
        s.syncs.clear();
        s.file_syncs.clear();
        s.fail = n;
    })
}
pub(crate) fn enumerate() {
    with(|s| s.entries += 1)
}
pub fn entries() -> usize {
    with(|s| std::mem::take(&mut s.entries))
}
pub(crate) fn mutation() {
    with(|s| s.mutations += 1)
}
pub fn mutations() -> usize {
    with(|s| s.mutations)
}
pub(crate) fn publishing() {
    with(|s| s.publications += 1)
}
/// Same-thread BytePlan::install entries after lock acquisition.
pub fn publications() -> usize {
    with(|s| s.publications)
}
pub fn writes() -> usize {
    with(|s| s.writes)
}
pub fn reset_writes() {
    with(|s| s.writes = 0)
}
pub fn on_write(f: fn(&str, &[u8])) {
    with(|s| s.observer = Some(f))
}
pub fn on_pin(f: impl FnOnce() + 'static) {
    with(|s| s.pin = Some(Box::new(f)))
}
pub fn before(f: impl FnOnce() + 'static) {
    with(|s| s.before = Some(Box::new(f)))
}
pub fn on_switch(f: fn(bool)) {
    with(|s| {
        s.before = Some(Box::new(move || f(false)));
        s.after = Some(Box::new(move || f(true)));
    })
}
pub(crate) fn pinned() {
    if let Some(f) = with(|s| s.pin.take()) {
        f()
    }
}
pub(crate) fn switching(after: bool) {
    if let Some(f) = with(|s| {
        if after {
            s.after.take()
        } else {
            s.before.take()
        }
    }) {
        f()
    }
}
pub(crate) fn request(id: ObjectId) {
    with(|s| s.requests.push(id))
}
pub(crate) fn observe(name: &str, bytes: &[u8]) {
    if let Some(f) = with(|s| {
        s.writes += 1;
        s.observer
    }) {
        f(name, bytes)
    }
}
pub(crate) fn barrier(file: &File) -> Result<()> {
    if with(|s| {
        let meta = file.metadata().unwrap();
        if meta.is_file() {
            s.file_syncs.push(meta.ino())
        }
        s.syncs.push(meta.ino());
        s.fail == s.syncs.len()
    }) {
        return Err(Io);
    }
    Ok(())
}
#[test]
fn unwind_restores_probes() {
    let _outer = scope();
    inject(3);
    on_pin(|| request(ObjectId::Sha256([1; 32])));
    let result = std::panic::catch_unwind(|| {
        let _inner = scope();
        inject(1);
        on_pin(|| panic!("inner"));
        observe("x", &[]);
        pinned();
    });
    assert_eq!(result.unwrap_err().downcast_ref::<&str>(), Some(&"inner"));
    assert_eq!(writes(), 0);
    assert_eq!(with(|s| s.fail), 3);
    pinned();
    pinned();
    assert_eq!(requests(), [ObjectId::Sha256([1; 32])]);
}

#[derive(Clone, Copy)]
pub enum Step {
    First,
    Before,
    After,
}
pub fn checkpoints(f: impl Fn(Step) -> bool + 'static) {
    with(|s| s.checkpoint = Some(Box::new(f)))
}
pub(crate) fn checkpoint(step: Step) -> Result<()> {
    if with(|s| s.checkpoint.as_ref().is_some_and(|f| !f(step))) {
        Err(Io)
    } else {
        Ok(())
    }
}
