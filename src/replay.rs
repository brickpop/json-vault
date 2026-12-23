//! Test-only owner. An image contains data, never a live database or its caches.
use crate::{
    Budget, Database, DbSchema, Document, Edit, Error, Limits, Outcome, Revision, Snapshot, View,
    edit::{Changes, reserve},
    validation::{MIB, charge},
};
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicBool, Ordering},
};

mod tests;

const BATCHES: usize = 1024;
const BYTES: usize = 128 * MIB;

#[derive(Clone, PartialEq)]
pub(super) enum Delta {
    Put(String, Document),
    Delete(String, String),
}

#[derive(PartialEq)]
struct Base {
    schema: DbSchema,
    committed: u64,
    rows: Vec<(String, Document)>,
}

#[derive(Clone, PartialEq)]
struct Batch {
    sequence: u64,
    ops: Vec<Delta>,
}

#[derive(Clone, PartialEq)]
pub(super) struct Image {
    base: Arc<Base>,
    batches: Arc<Vec<Arc<Batch>>>,
    count: usize,
    total: usize,
}

fn entry(name: &str, id: &str, row: Option<&Arc<crate::Row>>) -> Delta {
    match row {
        Some(row) => Delta::Put(name.into(), row.document.clone()),
        None => Delta::Delete(name.into(), id.into()),
    }
}

// Validated changes have bounded names, IDs and complete document costs.
// Both paths check the framing against freshly prepared rows.
fn charged(mut total: usize, changes: &Changes) -> Result<usize, Error> {
    charge(&mut total, 16, BYTES)?;
    for ((name, id), row) in changes {
        charge(&mut total, 9, BYTES)?;
        charge(&mut total, name.len(), BYTES)?;
        charge(
            &mut total,
            row.as_ref().map_or(id.len(), |r| r.cost.encoded),
            BYTES,
        )?;
    }
    Ok(total)
}

impl Image {
    pub(super) fn len(&self) -> usize {
        self.count
    }
    pub(super) fn bytes(&self) -> usize {
        self.total
    }

    fn append(&self, changes: &Changes) -> Result<Self, Error> {
        let mut count = self.count;
        charge(&mut count, 1, BATCHES)?;
        let total = charged(self.total, changes)?;
        let mut batches = Vec::new();
        batches
            .try_reserve_exact(count)
            .map_err(|_| Error::LimitExceeded)?;
        batches.extend(self.batches.iter().cloned());
        let mut ops = Vec::new();
        ops.try_reserve_exact(changes.len())
            .map_err(|_| Error::LimitExceeded)?;
        for ((name, id), row) in changes {
            ops.push(entry(name, id, row.as_ref()));
        }
        batches.push(Arc::new(Batch {
            sequence: count as u64,
            ops,
        }));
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
        let mut state = base.clone();
        let mut total = 0;
        for (index, batch) in image.batches.iter().enumerate() {
            if batch.sequence != index as u64 + 1 || batch.ops.is_empty() {
                return Err(Error::Document);
            }
            let edits = batch.ops.iter().map(|op| {
                Ok(match op {
                    Delta::Put(name, doc) => Edit::put(name, doc.clone()),
                    Delta::Delete(name, id) => Edit::delete(name, id),
                })
            });
            let (changes, budget) = state.prepare(edits, None)?;
            // The sorted map derives put IDs from the trusted primary key.
            // Every operation must change exactly its corresponding entry.
            if changes.len() != batch.ops.len() {
                return Err(Error::Document);
            }
            for (op, ((name, id), row)) in batch.ops.iter().zip(&changes) {
                let matches = match (op, row) {
                    (Delta::Put(n, doc), Some(r)) => n == name && doc == &r.document,
                    (Delta::Delete(n, key), None) => n == name && key == id,
                    _ => false,
                };
                if !matches {
                    return Err(Error::Document);
                }
            }
            state = state.stage(base, &changes, budget)?;
            total = charged(total, &changes)?;
        }
        if total != image.total {
            return Err(Error::Document);
        }
        Ok(Self::new(base.clone(), state, image.clone()))
    }
}
