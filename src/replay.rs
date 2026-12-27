//! Test-only owner. An image contains data, never a live database or its caches.
use crate::{
    Budget, Database, DbSchema, Document, Edit, Error, Limits, Outcome, Revision, Snapshot, View,
    edit::{Changes, reserve},
};
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicBool, Ordering},
};

mod tests;

pub(super) use crate::journal::Delta;
use crate::journal::{BATCHES, Batch, entry};
#[derive(PartialEq)]
struct Base {
    schema: DbSchema,
    committed: u64,
    rows: Vec<(String, Document)>,
}

#[derive(Clone, PartialEq)]
pub(super) struct Image {
    base: Arc<Base>,
    batches: Arc<Vec<Arc<Batch>>>,
    count: usize,
    total: usize,
}

impl Image {
    pub(super) fn len(&self) -> usize {
        self.count
    }
    pub(super) fn bytes(&self) -> usize {
        self.total
    }

    fn append(&self, changes: &Changes) -> Result<Self, Error> {
        let batch = Batch::prepare(self.count, self.total, changes)?;
        let count = self.count + 1;
        let total = self.total + batch.bytes;
        let mut batches = Vec::new();
        batches
            .try_reserve_exact(count)
            .map_err(|_| Error::LimitExceeded)?;
        batches.extend(self.batches.iter().cloned());
        batches.push(Arc::new(batch));
        Ok(Self {
            base: self.base.clone(),
            batches: Arc::new(batches),
            count,
            total,
        })
    }
}

#[derive(Clone)]
struct Published {
    state: Snapshot,
    image: Image,
}

pub(super) struct Draft {
    base: Snapshot,
    current: RwLock<Published>,
    writer: Mutex<()>,
    refuse: AtomicBool,
}

impl Draft {
    fn new(base: Snapshot, state: Snapshot, image: Image) -> Self {
        Self {
            base,
            current: RwLock::new(Published { state, image }),
            writer: Mutex::new(()),
            refuse: AtomicBool::new(false),
        }
    }
    pub(super) fn memory(
        schema: DbSchema,
        committed: u64,
        rows: Vec<(&str, Document)>,
        limits: Limits,
    ) -> Result<Self, Error> {
        let db = Database::memory_with_limits(schema.clone(), rows, limits)?;
        let base = &db.0.base;
        // Copy only validated documents once. Every frozen prefix shares this base.
        let rows = base
            .tables
            .iter()
            .flat_map(|(name, table)| {
                table
                    .rows
                    .values()
                    .map(move |row| (name.clone(), row.document.clone()))
            })
            .collect();
        let image = Image {
            base: Arc::new(Base {
                schema,
                committed,
                rows,
            }),
            batches: Arc::default(),
            count: 0,
            total: 0,
        };
        Ok(Self::new(base.clone(), base.clone(), image))
    }

    pub(super) fn view(&self) -> View {
        View(self.current.read().unwrap().state.clone())
    }
    pub(super) fn freeze(&self) -> Image {
        self.current.read().unwrap().image.clone()
    }

    pub(super) fn delta(&self) -> Vec<Delta> {
        let state = self.view().0;
        state
            .dirty
            .iter()
            .map(|(name, id)| entry(name, id, state.tables[name].rows.get(id.as_str())))
            .collect()
    }

    pub(super) fn apply(&self, revision: Revision, edits: Vec<Edit>) -> Result<Outcome, Error> {
        self.write(revision, |state| {
            state.prepare(edits.into_iter().map(Ok), None)
        })
    }
    pub(super) fn update_many(
        &self,
        revision: Revision,
        collection: &str,
        field: &str,
        value: &str,
        mut callback: impl FnMut(&mut Document) -> Result<(), Error>,
    ) -> Result<Outcome, Error> {
        self.write(revision, |state| {
            View(state.clone())
                .collection(collection)?
                .find()
                .where_eq(field, value)
                .prepare_update(&mut callback)
        })
    }

    fn write(
        &self,
        revision: Revision,
        prepare: impl FnOnce(&Snapshot) -> Result<(Changes, Budget), Error>,
    ) -> Result<Outcome, Error> {
        let _guard = reserve(&self.writer)?;
        let current = self.current.read().unwrap().clone();
        if current.state.revision != revision {
            return Err(Error::Stale);
        }
        let (changes, budget) = prepare(&current.state)?;
        let changed = changes.len();
        if changed == 0 {
            return Ok(Outcome { changed, revision });
        }
        let state = current.state.stage(&self.base, &changes, budget)?;
        let image = current.image.append(&changes)?;
        let revision = state.revision.clone();
        if self.refuse.swap(false, Ordering::Relaxed) {
            return Err(Error::LimitExceeded);
        }
        *self.current.write().unwrap() = Published { state, image };
        Ok(Outcome { changed, revision })
    }

    pub(super) fn replay(
        schema: DbSchema,
        committed: u64,
        limits: Limits,
        image: &Image,
    ) -> Result<Self, Error> {
        if schema != image.base.schema || committed != image.base.committed {
            return Err(Error::Schema);
        }
        if image.batches.len() > BATCHES {
            return Err(Error::LimitExceeded);
        }
        if image.batches.len() != image.count {
            return Err(Error::Document);
        }
        let rows = image
            .base
            .rows
            .iter()
            .map(|(name, doc)| (name.as_str(), doc.clone()))
            .collect();
        let db = Database::memory_with_limits(schema, rows, limits)?;
        let base = &db.0.base;
        let state =
            crate::journal::replay(base, image.batches.iter().map(Arc::as_ref), image.total)?;
        Ok(Self::new(base.clone(), state, image.clone()))
    }
}
