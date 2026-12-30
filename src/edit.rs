use crate::{Database, Document, Error, Key, Row, State, View, check_id, validation::Budget};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, TryLockError},
};

/// Equality identifies one snapshot, even after a net reversal.
#[derive(Clone, Debug)]
pub struct Revision(Arc<()>);
impl Revision {
    pub(super) fn fresh() -> Self {
        Self(Arc::new(()))
    }
}
impl PartialEq for Revision {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Revision {}
#[derive(Debug)]
pub struct Outcome {
    pub changed: usize,
    pub revision: Revision,
}

/// A replayable row edit. Put replaces a whole row; Update sets top-level
/// fields; Delete removes a row. Matching the variants exposes conflict edits.
#[derive(Clone, PartialEq, Eq)]
pub enum Edit {
    Put {
        collection: String,
        document: Document,
    },
    Update {
        collection: String,
        id: String,
        fields: Document,
    },
    Delete {
        collection: String,
        id: String,
    },
}

impl std::fmt::Debug for Edit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Only the schema can identify the primary key in a document.
            Self::Put { collection, .. } => f
                .debug_struct("Put")
                .field("collection", collection)
                .finish(),
            Self::Update { collection, id, .. } => f
                .debug_struct("Update")
                .field("collection", collection)
                .field("id", id)
                .finish(),
            Self::Delete { collection, id } => f
                .debug_struct("Delete")
                .field("collection", collection)
                .field("id", id)
                .finish(),
        }
    }
}

impl Edit {
    pub(crate) fn key(&self, state: &State) -> Result<Key, Error> {
        let name = match self {
            Edit::Put { collection, .. }
            | Edit::Update { collection, .. }
            | Edit::Delete { collection, .. } => collection.clone(),
        };
        let table = state.tables.get(&name).ok_or(Error::Collection)?;
        let id = match self {
            Edit::Put { document, .. } => document
                .get(&table.model.id)
                .and_then(Document::as_str)
                .ok_or(Error::Document)?,
            Edit::Update { id, .. } | Edit::Delete { id, .. } => id,
        }
        .to_owned();
        if matches!(self, Edit::Put { .. }) {
            check_id(&id)?;
        }
        Ok((name, id))
    }

    /// Insert a row or replace the whole row with the same primary key.
    pub fn put(collection: &str, document: Document) -> Self {
        Self::Put {
            collection: collection.into(),
            document,
        }
    }
    /// Set top-level fields on an existing row. A nested object replaces its whole field.
    pub fn update(collection: &str, id: &str, fields: Document) -> Self {
        Self::Update {
            collection: collection.into(),
            id: id.into(),
            fields,
        }
    }
    pub fn delete(collection: &str, id: &str) -> Self {
        Self::Delete {
            collection: collection.into(),
            id: id.into(),
        }
    }
}
pub(super) type Changes = BTreeMap<Key, Option<Arc<Row>>>;

impl View {
    /// Preview a batch against this snapshot without publishing it. The same
    /// row, reference and limit checks as [Database::apply] run even on an old view.
    ///
    /// A changed preview has its own revision. A no-op keeps this revision.
    /// To publish, pass the original view's revision and the same edits to
    /// [Database::apply]. On [Error::Stale], preview again on a fresh view.
    /// Previews can be chained, but combining edits to the same row in one
    /// batch returns [Error::Duplicate].
    pub fn with(&self, edits: Vec<Edit>) -> Result<View, Error> {
        let (changes, budget) = self.0.prepare(edits.into_iter().map(Ok))?;
        if changes.is_empty() {
            return Ok(View(self.0.clone()));
        }
        Ok(View(Arc::new(self.0.stage(&changes, budget)?)))
    }
}

impl Database {
    /// Publish all changes against one current revision. A stale or foreign
    /// token fails even for an empty batch. Missing deletes are no-ops.
    pub fn apply(&self, base: Revision, edits: Vec<Edit>) -> Result<Outcome, Error> {
        self.write(base, |current| current.prepare(edits.into_iter().map(Ok)))
    }

    pub(super) fn write(
        &self,
        base: Revision,
        prepare: impl FnOnce(&State) -> Result<(Changes, Budget), Error>,
    ) -> Result<Outcome, Error> {
        let _guard = reserve(&self.0.writer)?;
        let current = self.0.snapshot();
        if base != current.revision {
            return Err(Error::Stale);
        }
        let (changes, budget) = prepare(&current)?;
        let changed = changes.len();
        if changed == 0 {
            return Ok(Outcome {
                changed,
                revision: base,
            });
        }
        self.publish(&current, changes, budget)
    }

    // The caller holds the writer reservation and checked the base revision.
    pub(crate) fn publish(
        &self,
        current: &crate::Snapshot,
        changes: Changes,
        budget: Budget,
    ) -> Result<Outcome, Error> {
        let changed = changes.len();
        let mut next = current.stage(&changes, budget)?;
        // A save can replace the baseline during a callback or while staging.
        // Only this writer can change the live rows.
        let mut versions = self.0.versions.write().unwrap();
        if !Arc::ptr_eq(current, &versions.live) {
            next.dirty.clone_from(&versions.live.dirty);
        }
        for key in changes.keys() {
            if versions.base.document(key) == next.document(key) {
                next.dirty.remove(key);
            } else {
                next.dirty.insert(key.clone());
            }
        }
        let revision = next.revision.clone();
        versions.live = Arc::new(next);
        Ok(Outcome { changed, revision })
    }
}

pub(super) fn reserve(
    writer: &std::sync::Mutex<()>,
) -> Result<std::sync::MutexGuard<'_, ()>, Error> {
    let guard = match writer.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => return Err(Error::Busy),
        Err(TryLockError::Poisoned(error)) => {
            // Only exclusion lives here. Snapshot access has its own lock.
            let guard = error.into_inner();
            writer.clear_poison();
            guard
        }
    };
    Ok(guard)
}

impl State {
    #[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
    pub(crate) fn edit(&self, key: &Key) -> Edit {
        match self.document(key) {
            Some(doc) => Edit::put(&key.0, doc.clone()),
            None => Edit::delete(&key.0, &key.1),
        }
    }

    pub(super) fn document(&self, (name, id): &Key) -> Option<&Document> {
        self.tables[name].rows.get(id.as_str()).map(|r| &r.document)
    }

    fn stage(&self, changes: &Changes, budget: Budget) -> Result<State, Error> {
        let mut next = self.candidate(changes, budget)?;
        next.check_links(self, changes)?;
        for ((collection, id), new) in changes {
            let Some(row) = new else { continue };
            let table = &next.tables[collection];
            for field in &table.model.unique {
                let Some(value) = row.text(field) else {
                    continue;
                };
                if self.tables[collection]
                    .rows
                    .get(id.as_str())
                    .and_then(|r| r.text(field))
                    != Some(value)
                    && table.indexes[field][&Some(Arc::from(value))].len() > 1
                {
                    return Err(Error::Unique);
                }
            }
        }
        next.revision = Revision::fresh();
        Ok(next)
    }
    pub(super) fn candidate(&self, changes: &Changes, budget: Budget) -> Result<State, Error> {
        let mut next = self.clone();
        next.budget = budget;
        for ((collection, id), new) in changes {
            let old = self.tables[collection].rows.get(id.as_str());
            let table = next.tables.get_mut(collection).unwrap();
            let key: Arc<str> = Arc::from(id.as_str());
            table.update_indexes(
                &key,
                old.map(AsRef::as_ref),
                new.as_deref(),
                &mut next.budget,
            )?;
            let rows = Arc::make_mut(&mut table.rows);
            if let Some(row) = new {
                rows.insert(key, row.clone());
            } else {
                rows.remove(id.as_str());
            }
        }
        next.budget.check_memory(next.limits.memory_bytes)?;

        Ok(next)
    }

    pub(super) fn prepare(
        &self,
        edits: impl Iterator<Item = Result<Edit, Error>>,
    ) -> Result<(Changes, Budget), Error> {
        let mut seen = BTreeSet::new();
        let mut changes = Changes::new();
        let mut budget = self.budget;
        let mut output = Budget::default();
        for edit in edits {
            let edit = edit?;
            let key = edit.key(self)?;
            let table = &self.tables[&key.0];
            let id = &key.1;
            if !seen.insert(key.clone()) {
                return Err(Error::Duplicate);
            }
            let old = table.rows.get(id.as_str());
            let document = match edit {
                Edit::Put { document, .. } => Some(document),
                Edit::Update { fields, .. } => {
                    let old = old.ok_or(Error::Missing)?;
                    let Document::Object(fields) = fields else {
                        return Err(Error::Document);
                    };
                    let mut merged = old.document.clone();
                    merged.as_object_mut().unwrap().extend(fields);
                    if merged.get(&table.model.id).and_then(Document::as_str) != Some(id.as_str()) {
                        return Err(Error::Document);
                    }
                    Some(merged)
                }
                Edit::Delete { .. } => None,
            };
            if old.map(|r| &r.document) == document.as_ref() {
                continue;
            }
            let cost = if let Some(doc) = &document {
                let mut cost = Budget::default();
                cost.measure(&table.model, doc)?;
                cost
            } else {
                Budget::default()
            };
            if let Some(row) = old {
                budget.remove(row.cost);
            }
            if document.is_some() {
                output.add(cost, self.limits.rows, self.limits.memory_bytes)?;
            }
            changes.insert(
                key,
                document.map(|document| Arc::new(Row { document, cost })),
            );
        }
        // Check the final aggregate independent of delete/insert order.
        budget.add(output, self.limits.rows, usize::MAX)?;
        Ok((changes, budget))
    }

    fn check_links(&mut self, old: &Self, changes: &Changes) -> Result<(), Error> {
        for ((collection, id), new) in changes {
            let source = &old.tables[collection];
            let prior = source.rows.get(id.as_str());

            source.model.root.links(
                prior.map(|r| &r.document).unwrap_or(&Document::Null),
                new.as_ref().map(|r| &r.document).unwrap_or(&Document::Null),
                &mut |target, from, to| {
                    let dest = self.tables.get_mut(target).unwrap();
                    let counts = Arc::make_mut(&mut dest.incoming);
                    if let Some(key) = from {
                        let n = counts.get_mut(key).unwrap();
                        *n -= 1;
                        if *n == 0 {
                            counts.remove(key);
                        }
                    }
                    if let Some(key) = to {
                        let (key, _) = dest.rows.get_key_value(key).ok_or(Error::Reference)?;
                        *counts.entry(key.clone()).or_default() += 1;
                    }
                    Ok(())
                },
            )?;
        }
        // A deletion may affect unchanged documents in unrelated tables.
        for ((collection, id), new) in changes {
            if new.is_none() && self.tables[collection].incoming.contains_key(id.as_str()) {
                return Err(Error::Reference);
            }
        }
        Ok(())
    }
}
