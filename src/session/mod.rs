//! Single-owner editing with a volatile save destination.
use crate::{
    Budget, Database, DbSchema, Document, Edit, Error, Limits, Outcome, Query, Revision, Snapshot,
    View, edit::Changes, journal::Batch,
};
use SessionError::*;
use std::sync::Arc;

#[cfg(test)]
#[path = "../../tests/support/passed.rs"]
mod passed;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionError {
    Core(Error),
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
impl Terminal {
    fn result(self) -> Result<Settlement, SessionError> {
        match self {
            Self::Confirmed => Ok(Settlement::Confirmed),
            Self::Unchanged => Ok(Settlement::Unchanged),
            Self::Refused => Err(Refused),
        }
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
pub struct Session {
    editor: Editor,
    slot: Slot,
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
    prior: Slot,
    target: Slot,
    prefix: usize,
    bytes: usize,
    phase: Phase,
}
enum Phase {
    Prepared,
    Pending,
    Recorded(Terminal),
}
enum Save {
    Idle(Option<(SaveId, Terminal)>),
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
        Ok(Self {
            editor: Editor {
                saved: saved.clone(),
                live: saved.clone(),
                log: Vec::new(),
                bytes: 0,
                save: Save::Idle(None),
            },
            slot: Slot {
                id: SaveId::new(),
                rows: saved,
            },
            #[cfg(test)]
            controls: Controls::default(),
        })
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
                        Phase::Recorded(t) => SaveState::Finishing(id, t),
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
    pub fn prepare_save(&mut self, revision: Revision) -> Result<Option<SaveId>, SessionError> {
        self.editor.save.idle()?;
        self.current(revision)?;
        let e = &mut self.editor;
        if e.live.dirty.is_empty() {
            return Ok(None);
        }
        let id = SaveId::new();
        let attempt = Attempt {
            prior: self.slot.clone(),
            target: Slot {
                id: id.clone(),
                rows: e.live.clone(),
            },
            prefix: e.log.len(),
            bytes: e.bytes,
            phase: Phase::Prepared,
        };
        #[cfg(test)]
        self.controls.check(Stop::BeforePrepare)?;
        e.save = Save::Active(attempt);
        #[cfg(test)]
        self.controls.check(Stop::Prepared)?;
        Ok(Some(id))
    }
    pub fn cancel_save(&mut self, id: SaveId) -> Result<(), SessionError> {
        let a = self.editor.save.attempt(&id)?;
        if !matches!(a.phase, Phase::Prepared) {
            return Err(Busy);
        }
        self.editor.save = Save::Idle(None);
        Ok(())
    }
    /// Consume the plan once. Resolve the ID even after a successful return.
    pub fn publish_once(&mut self, id: SaveId) -> Result<(), SessionError> {
        let a = self.editor.save.attempt(&id)?;
        if !matches!(a.phase, Phase::Prepared) {
            return Err(Busy);
        }
        #[cfg(test)]
        if std::mem::take(&mut self.controls.refuse) {
            a.phase = Phase::Recorded(Terminal::Refused);
            self.controls.check(Stop::Recorded)?;
            return self.finish().map(drop);
        }
        a.phase = Phase::Pending;
        #[cfg(test)]
        {
            self.controls.sent += 1;
            if std::mem::take(&mut self.controls.skip) {
                return Ok(());
            }
        }
        if self.slot.same(&a.prior) {
            self.slot = a.target.clone()
        }
        Ok(())
    }
    /// Observe once per pending lookup. A recorded result retries only local work.
    pub fn resolve(&mut self, id: SaveId) -> Result<Settlement, SessionError> {
        if let Save::Idle(Some((last, t))) = &self.editor.save
            && last == &id
        {
            return t.result();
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
        // Publication is synchronous. Pending cannot have a future switch.
        a.phase = if self.slot.same(&a.target) {
            Phase::Recorded(Terminal::Confirmed)
        } else if self.slot.same(&a.prior) {
            Phase::Recorded(Terminal::Unchanged)
        } else {
            return Ok(Settlement::Unresolved);
        };
        #[cfg(test)]
        self.controls.check(Stop::Recorded)?;
        self.finish()
    }
    fn finish(&mut self) -> Result<Settlement, SessionError> {
        let Save::Active(a) = &self.editor.save else {
            unreachable!()
        };
        let Phase::Recorded(t) = a.phase else {
            unreachable!()
        };
        let save = Save::Idle(Some((a.target.id.clone(), t)));
        if t == Terminal::Confirmed {
            #[cfg(test)]
            if self.controls.failures > 0 {
                self.controls.failures -= 1;
                return Err(HandoverIncomplete);
            }
            let next = self.editor.rebase(a, save)?;
            drop(std::mem::replace(&mut self.editor, next));
        } else {
            self.editor.save = save
        }
        #[cfg(test)]
        self.controls.check(Stop::Installed)?;
        t.result()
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
    fn rebase(&self, a: &Attempt, save: Save) -> Result<Self, SessionError> {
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
        let mut saved = (*a.target.rows).clone();
        saved.revision = Revision::fresh();
        if log.is_empty() {
            saved.dirty.clear();
            let saved = Arc::new(saved);
            return Ok(Self {
                live: saved.clone(),
                saved,
                log,
                bytes,
                save,
            });
        }
        let mut live = (*self.live).clone();
        // A row equal to the old base at both pins cannot differ between them.
        live.dirty.append(&mut saved.dirty);
        live.dirty.retain(|(name, id)| {
            let prior = saved.tables[name].rows.get(id.as_str());
            let now = live.tables[name].rows.get(id.as_str());
            prior.map(|r| &r.document) != now.map(|r| &r.document)
        });
        live.revision = Revision::fresh();
        Ok(Self {
            saved: Arc::new(saved),
            live: Arc::new(live),
            log,
            bytes,
            save,
        })
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Eq, PartialEq)]
enum Stop {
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
