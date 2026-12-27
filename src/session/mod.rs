//! One editor, one outstanding save and volatile drafts.
#[cfg(all(target_os = "linux", feature = "client-codec"))]
mod registered;
use crate::{
    Budget, Database, DbSchema, Document, Edit, Error, Limits, Outcome, Query, Revision, Snapshot,
    View, edit::Changes, journal::Batch,
};
use SessionError::*;
#[cfg(all(target_os = "linux", feature = "client-codec"))]
pub use registered::Registered;
use std::sync::Arc;

#[cfg(test)]
#[path = "../../tests/support/passed.rs"]
mod passed;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionError {
    Core(Error),
    #[cfg(all(target_os = "linux", feature = "client-codec"))]
    Store(crate::store::ClientError),
    Busy,
    Binding,
    Refused,
    HandoverIncomplete,
}
impl From<Error> for SessionError {
    fn from(e: Error) -> Self {
        Self::Core(e)
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct SaveId(Revision);
impl std::fmt::Debug for SaveId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SaveId(..)")
    }
}
impl SaveId {
    fn new() -> Self {
        Self(Revision::fresh())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Protection {
    MemoryOnly,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Settlement {
    Confirmed,
    Unchanged,
    Unresolved,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Terminal {
    Confirmed,
    Unchanged,
    Refused,
}
type OutcomeOfSave = Result<Settlement, SessionError>;
fn terminal(result: &OutcomeOfSave) -> Terminal {
    match result {
        Ok(Settlement::Confirmed) => Terminal::Confirmed,
        Ok(Settlement::Unchanged) => Terminal::Unchanged,
        Err(_) => Terminal::Refused,
        Ok(Settlement::Unresolved) => unreachable!(),
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaveState {
    Idle,
    Prepared(SaveId),
    Pending(SaveId),
    Finishing(SaveId, Terminal),
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Status {
    pub dirty: bool,
    pub protection: Protection,
    pub save: SaveState,
    pub last: Option<SaveId>,
}

/// A private in-memory destination. A confirmed save lasts only for this session.
pub struct Memory {
    slot: Slot,
    prior: Slot,
}

/// Share pinned views with readers. Keep the owner alive through resolution.
pub struct Session<B = Memory> {
    editor: Editor,
    binding: B,
    #[cfg(test)]
    controls: Controls,
}
struct Editor {
    saved: Snapshot,
    live: Snapshot,
    log: Vec<Batch>,
    bytes: usize,
    save: Save,
}
#[derive(Clone)]
struct Slot {
    id: SaveId,
    rows: Snapshot,
}
impl Slot {
    fn same(&self, other: &Self) -> bool {
        self.id == other.id && Arc::ptr_eq(&self.rows, &other.rows)
    }
}
struct Attempt {
    target: Slot,
    prefix: usize,
    bytes: usize,
    phase: Phase,
}
enum Phase {
    Prepared,
    Pending,
    Recorded(OutcomeOfSave),
}
enum Save {
    Idle(Option<(SaveId, OutcomeOfSave)>),
    Active(Attempt),
}
impl Save {
    fn idle(&self) -> Result<(), SessionError> {
        if matches!(self, Self::Idle(_)) {
            Ok(())
        } else {
            Err(Busy)
        }
    }
    fn editing(&self) -> Result<(), SessionError> {
        if matches!(self,Self::Active(a) if matches!(a.phase,Phase::Recorded(_))) {
            Err(Busy)
        } else {
            Ok(())
        }
    }
    fn attempt(&mut self, id: &SaveId) -> Result<&mut Attempt, SessionError> {
        match self {
            Self::Active(a) if a.target.id == *id => Ok(a),
            Self::Idle(Some((last, _))) if last == id => Err(Busy),
            _ => Err(Binding),
        }
    }
}

impl Session {
    pub fn memory(
        schema: DbSchema,
        rows: Vec<(&str, Document)>,
        limits: Limits,
    ) -> Result<Self, SessionError> {
        let db = Database::memory_with_limits(schema, rows, limits)?;
        let saved = db.0.base.clone();
        let slot = Slot {
            id: SaveId::new(),
            rows: saved.clone(),
        };
        Ok(Self::start(
            saved,
            Memory {
                prior: slot.clone(),
                slot,
            },
        ))
    }
    pub fn prepare_save(&mut self, revision: Revision) -> Result<Option<SaveId>, SessionError> {
        let Some(a) = self.freeze(revision)? else {
            return Ok(None);
        };
        #[cfg(test)]
        self.controls.check(Stop::BeforePrepare)?;
        self.binding.prior = self.binding.slot.clone();
        self.install(a)
    }
}
impl<B> Session<B> {
    fn start(saved: Snapshot, binding: B) -> Self {
        Self {
            editor: Editor {
                live: saved.clone(),
                saved,
                log: Vec::new(),
                bytes: 0,
                save: Save::Idle(None),
            },
            binding,
            #[cfg(test)]
            controls: Controls::default(),
        }
    }
    pub fn view(&self) -> View {
        View(self.editor.live.clone())
    }
    pub fn saved(&self) -> View {
        View(self.editor.saved.clone())
    }
    pub fn status(&self) -> Status {
        let (save, last) = match &self.editor.save {
            Save::Idle(last) => (SaveState::Idle, last.as_ref().map(|(id, _)| id.clone())),
            Save::Active(a) => {
                let id = a.target.id.clone();
                (
                    match a.phase {
                        Phase::Prepared => SaveState::Prepared(id),
                        Phase::Pending => SaveState::Pending(id),
                        Phase::Recorded(ref t) => SaveState::Finishing(id, terminal(t)),
                    },
                    None,
                )
            }
        };
        Status {
            dirty: !self.editor.live.dirty.is_empty(),
            save,
            last,
            protection: Protection::MemoryOnly,
        }
    }
    fn current(&self, revision: Revision) -> Result<(), SessionError> {
        if self.editor.live.revision == revision {
            Ok(())
        } else {
            Err(Core(Error::Stale))
        }
    }
    pub fn apply(&mut self, revision: Revision, edits: Vec<Edit>) -> Result<Outcome, SessionError> {
        self.editor.save.editing()?;
        self.current(revision)?;
        let prepared = self.editor.live.prepare(edits.into_iter().map(Ok), None)?;
        self.editor.append(prepared)
    }
    pub fn update_many(
        &mut self,
        query: Query,
        mut edit: impl FnMut(&mut Document) -> Result<(), Error>,
    ) -> Result<Outcome, SessionError> {
        self.editor.save.editing()?;
        if !query.pinned_to(&self.editor.live) {
            return Err(Core(Error::Stale));
        }
        self.editor.append(query.prepare_update(&mut edit)?)
    }
    pub fn discard(&mut self, revision: Revision) -> Result<(), SessionError> {
        self.editor.save.idle()?;
        self.current(revision)?;
        let e = &mut self.editor;
        if !e.log.is_empty() {
            let mut restored = (*e.saved).clone();
            restored.revision = Revision::fresh();
            e.live = Arc::new(restored);
            e.log.clear();
            e.bytes = 0;
        }
        Ok(())
    }
    fn freeze(&self, revision: Revision) -> Result<Option<Attempt>, SessionError> {
        self.editor.save.idle()?;
        self.current(revision)?;
        let e = &self.editor;
        if e.live.dirty.is_empty() {
            return Ok(None);
        }
        Ok(Some(Attempt {
            target: Slot {
                id: SaveId::new(),
                rows: e.live.clone(),
            },
            prefix: e.log.len(),
            bytes: e.bytes,
            phase: Phase::Prepared,
        }))
    }
    fn install(&mut self, a: Attempt) -> Result<Option<SaveId>, SessionError> {
        let id = a.target.id.clone();
        self.editor.save = Save::Active(a);
        #[cfg(test)]
        self.controls.check(Stop::Prepared)?;
        Ok(Some(id))
    }
}

// Implemented only by the two bindings. No caller-supplied settlement.
trait Destination {
    fn publish(&mut self, a: &mut Attempt) -> Result<(), SessionError>;
    fn observe(&mut self, a: &Attempt) -> Settlement;
    fn stage(
        &self,
        editor: &Editor,
        a: &Attempt,
        log: &[Batch],
        bytes: usize,
    ) -> Result<(Snapshot, Snapshot), SessionError>;
    fn promote(&mut self) -> Result<(), SessionError>;
    fn retire(&mut self) {}
}
#[allow(private_bounds)]
impl<B: Destination> Session<B> {
    pub fn cancel_save(&mut self, id: SaveId) -> Result<(), SessionError> {
        let a = self.editor.save.attempt(&id)?;
        if !matches!(a.phase, Phase::Prepared) {
            return Err(Busy);
        }
        self.editor.save = Save::Idle(None);
        self.binding.retire();
        Ok(())
    }
    /// Consume the plan once. Resolve the ID even after a successful return.
    pub fn publish_once(&mut self, id: SaveId) -> Result<(), SessionError> {
        let a = self.editor.save.attempt(&id)?;
        if !matches!(a.phase, Phase::Prepared) {
            return Err(Busy);
        }
        #[cfg(test)]
        {
            if std::mem::take(&mut self.controls.refuse) {
                a.phase = Phase::Recorded(Err(Refused));
                self.controls.check(Stop::Recorded)?;
                return self.finish().map(drop);
            }
            self.controls.sent += 1;
            if std::mem::take(&mut self.controls.skip) {
                a.phase = Phase::Pending;
                return Ok(());
            }
        }
        let reply = self.binding.publish(a);
        if matches!(a.phase, Phase::Recorded(_)) {
            #[cfg(test)]
            self.controls.check(Stop::Recorded)?;
            return self.finish().map(drop);
        }
        reply
    }
    /// Observe once per pending lookup. A recorded result retries only local work.
    pub fn resolve(&mut self, id: SaveId) -> Result<Settlement, SessionError> {
        if let Save::Idle(Some((last, t))) = &self.editor.save
            && last == &id
        {
            return t.clone();
        }
        let a = self.editor.save.attempt(&id)?;
        match a.phase {
            Phase::Prepared => return Err(Busy),
            Phase::Recorded(_) => return self.finish(),
            Phase::Pending => {}
        }
        #[cfg(test)]
        {
            self.controls.observed += 1;
            if std::mem::take(&mut self.controls.unavailable) {
                return Ok(Settlement::Unresolved);
            }
        }
        let settlement = self.binding.observe(a);
        if settlement == Settlement::Unresolved {
            return Ok(settlement);
        }
        a.phase = Phase::Recorded(Ok(settlement));
        #[cfg(test)]
        self.controls.check(Stop::Recorded)?;
        self.finish()
    }
    fn finish(&mut self) -> Result<Settlement, SessionError> {
        let Save::Active(a) = &self.editor.save else {
            unreachable!()
        };
        let Phase::Recorded(ref t) = a.phase else {
            unreachable!()
        };
        let result = t.clone();
        let save = Save::Idle(Some((a.target.id.clone(), result.clone())));
        if result == Ok(Settlement::Confirmed) {
            #[cfg(test)]
            if self.controls.failures > 0 {
                self.controls.failures -= 1;
                return Err(HandoverIncomplete);
            }
            let next = self.editor.rebase(a, save, &self.binding)?;
            #[cfg(test)]
            self.controls.check(Stop::Staged)?;
            self.binding.promote()?;
            let obsolete = std::mem::replace(&mut self.editor, next);
            drop(obsolete);
        } else {
            self.editor.save = save
        }
        self.binding.retire();
        #[cfg(test)]
        self.controls.check(Stop::Installed)?;
        result
    }
}

impl Editor {
    fn append(&mut self, (changes, budget): (Changes, Budget)) -> Result<Outcome, SessionError> {
        let changed = changes.len();
        if changed != 0 {
            let live = self.live.stage(&self.saved, &changes, budget)?;
            let batch = Batch::prepare(self.log.len(), self.bytes, &changes)?;
            self.log
                .try_reserve(1)
                .map_err(|_| Core(Error::LimitExceeded))?;
            self.bytes += batch.bytes;
            self.log.push(batch);
            self.live = live;
        }
        Ok(Outcome {
            changed,
            revision: self.live.revision.clone(),
        })
    }
    fn rebase(
        &self,
        a: &Attempt,
        save: Save,
        binding: &impl Destination,
    ) -> Result<Self, SessionError> {
        let suffix = self.log.get(a.prefix..).ok_or(HandoverIncomplete)?;
        let bytes = self.bytes.checked_sub(a.bytes).ok_or(HandoverIncomplete)?;
        let mut log = Vec::new();
        log.try_reserve_exact(suffix.len())
            .map_err(|_| HandoverIncomplete)?;
        let mut total = 0usize;
        for (i, batch) in suffix.iter().enumerate() {
            total = total.checked_add(batch.bytes).ok_or(HandoverIncomplete)?;
            log.push(Batch {
                sequence: i as u64 + 1,
                ..batch.clone()
            });
        }
        if total != bytes {
            return Err(HandoverIncomplete);
        }
        let (saved, live) = binding.stage(self, a, &log, bytes)?;
        Ok(Self {
            saved,
            live,
            log,
            bytes,
            save,
        })
    }
}
impl Destination for Memory {
    fn publish(&mut self, a: &mut Attempt) -> Result<(), SessionError> {
        a.phase = Phase::Pending;
        if self.slot.same(&self.prior) {
            self.slot = a.target.clone();
        }
        Ok(())
    }
    fn observe(&mut self, a: &Attempt) -> Settlement {
        if self.slot.same(&a.target) {
            Settlement::Confirmed
        } else if self.slot.same(&self.prior) {
            Settlement::Unchanged
        } else {
            Settlement::Unresolved
        }
    }
    fn promote(&mut self) -> Result<(), SessionError> {
        self.prior = self.slot.clone();
        Ok(())
    }
    fn stage(
        &self,
        editor: &Editor,
        a: &Attempt,
        log: &[Batch],
        _: usize,
    ) -> Result<(Snapshot, Snapshot), SessionError> {
        let mut saved = (*a.target.rows).clone();
        saved.revision = Revision::fresh();
        if log.is_empty() {
            saved.dirty.clear();
            let saved = Arc::new(saved);
            return Ok((saved.clone(), saved));
        }
        let mut live = (*editor.live).clone();
        // A row equal to the old base at both pins cannot differ between them.
        live.dirty.append(&mut saved.dirty);
        live.dirty.retain(|(name, id)| {
            let prior = saved.tables[name].rows.get(id.as_str());
            let now = live.tables[name].rows.get(id.as_str());
            prior.map(|r| &r.document) != now.map(|r| &r.document)
        });
        live.revision = Revision::fresh();
        Ok((Arc::new(saved), Arc::new(live)))
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Stop {
    Staged,
    BeforePrepare,
    Prepared,
    Recorded,
    Installed,
}
#[cfg(test)]
#[derive(Default)]
struct Controls {
    stop: Option<Stop>,
    failures: usize,
    skip: bool,
    refuse: bool,
    unavailable: bool,
    sent: usize,
    observed: usize,
}
#[cfg(test)]
impl Controls {
    fn check(&mut self, point: Stop) -> Result<(), SessionError> {
        if self.stop == Some(point) {
            self.stop = None;
            #[cfg(panic = "unwind")]
            panic!("session interruption");
            #[cfg(not(panic = "unwind"))]
            return Err(HandoverIncomplete);
        }
        Ok(())
    }
}

#[cfg(all(
    test,
    target_os = "linux",
    feature = "client-codec",
    feature = "local-git"
))]
impl<B> Session<B> {
    pub(crate) fn stop_at(&mut self, point: Stop) {
        self.controls.stop = Some(point)
    }
    pub(crate) fn with_bad_suffix(&mut self, f: impl FnOnce(&mut Self)) {
        let ops = std::mem::take(&mut self.editor.log.last_mut().unwrap().ops);
        f(self);
        self.editor.log.last_mut().unwrap().ops = ops;
    }
}
