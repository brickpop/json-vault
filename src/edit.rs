use crate::{
    Database, Document, Error, Key, Row, State, check_id,
    schema::NAME,
    validation::{self, Budget, MIB, charge},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, TryLockError},
};

/// Equality identifies one published snapshot, even after a net reversal.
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

/// The target ID is explicit for replace and delete. Put derives it from
/// the model's primary key. Name errors are deferred until admission.
pub struct Edit {
    collection: Result<String, Error>,
    target: Option<Result<String, Error>>,
    document: Option<Document>,
}

fn bounded(value: &str) -> Result<String, Error> {
    if value.len() > NAME {
        return Err(Error::LimitExceeded);
    }
    Ok(value.to_owned())
}
impl Edit {
    // Own the private copy before calling out. Drop also covers a callback
    // error or unwind with an arbitrarily deep replacement.
    pub(super) fn transform(
        collection: &str,
        id: &str,
        document: Document,
        callback: impl FnOnce(&mut Document) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let mut edit = Self::replace(collection, id, document);
        callback(edit.document.as_mut().unwrap())?;
        Ok(edit)
    }

    pub fn put(collection: &str, document: Document) -> Self {
        Self {
            collection: bounded(collection),
            target: None,
            document: Some(document),
        }
    }
    pub fn replace(collection: &str, id: &str, document: Document) -> Self {
        Self {
            collection: bounded(collection),
            target: Some(bounded(id)),
            document: Some(document),
        }
    }
    pub fn delete(collection: &str, id: &str) -> Self {
        Self {
            collection: bounded(collection),
            target: Some(bounded(id)),
            document: None,
        }
    }
}
impl Drop for Edit {
    fn drop(&mut self) {
        if let Some(value) = self.document.take() {
            validation::discard(value);
        }
    }
}

pub(super) type Changes = BTreeMap<Key, Option<Arc<Row>>>;

impl Database {
    /// Publish all changes against one current revision. A stale or foreign
    /// token fails even for an empty batch. Missing deletes are no-ops.
    pub fn apply(&self, base: Revision, edits: Vec<Edit>) -> Result<Outcome, Error> {
        self.write(base, |current| {
            current.prepare(edits.into_iter().map(Ok), None)
        })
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
        let next = current.stage(&self.0.base, &changes, budget)?;
        let revision = next.revision.clone();
        *self.0.current.write().unwrap() = next;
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
    pub(super) fn stage(
        &self,
        original_base: &State,
        changes: &Changes,
        budget: Budget,
    ) -> Result<Arc<State>, Error> {
        #[cfg(test)]
        work(|w| {
            w.tables += self.tables.len();
            w.index_handles += self.tables.values().map(|t| t.indexes.len()).sum::<usize>();
            w.dirty += self.dirty.len();
        });
        let mut next = self.clone();
        next.budget = budget;
        for ((collection, id), new) in changes {
            let old = self.tables[collection].rows.get(id.as_str());
            let table = next.tables.get_mut(collection).unwrap();
            let key: Arc<str> = Arc::from(id.as_str());
            table.update_indexes(&key, old.map(AsRef::as_ref), new.as_deref());
            #[cfg(test)]
            if Arc::strong_count(&table.rows) > 1 {
                work(|w| w.row_keys += table.rows.len());
            }
            let rows = Arc::make_mut(&mut table.rows);
            if let Some(row) = new {
                rows.insert(key, row.clone());
            } else {
                rows.remove(id.as_str());
            }
            let original = original_base.tables[collection].rows.get(id.as_str());
            let dirty_key = (collection.clone(), id.clone());
            if original.map(|row| &row.document) == new.as_ref().map(|row| &row.document) {
                next.dirty.remove(&dirty_key);
            } else {
                next.dirty.insert(dirty_key);
            }
        }
        next.check_links(self, changes)?;
        next.revision = Revision::fresh();
        Ok(Arc::new(next))
    }

    pub(super) fn prepare(
        &self,
        edits: impl ExactSizeIterator<Item = Result<Edit, Error>>,
        output_limit: Option<usize>,
    ) -> Result<(Changes, Budget), Error> {
        if edits.len() > 100_000 {
            return Err(Error::LimitExceeded);
        }
        let mut seen = BTreeSet::new();
        let mut changes = Changes::new();
        let mut input = 0;
        let mut budget = self.budget;
        let mut output = 0;
        for edit in edits {
            let mut edit = edit?;
            let name = edit.collection.as_deref().map_err(|e| *e)?;
            let table = self.tables.get(name).ok_or(Error::Collection)?;
            let id = match &edit.target {
                Some(target) => target.as_deref().map_err(|e| *e)?,
                None => edit
                    .document
                    .as_ref()
                    .unwrap()
                    .get(&table.model.id)
                    .and_then(Document::as_str)
                    .ok_or(Error::Document)?,
            };
            check_id(id)?;
            charge(&mut input, name.len() + id.len(), 64 * MIB)?;
            let old = table.rows.get(id);
            if edit.target.is_some()
                && let Some(doc) = &edit.document
                && doc.get(&table.model.id).and_then(Document::as_str) != Some(id)
            {
                return Err(Error::Document);
            }
            // Equality against a validated row cannot descend beyond its shape.
            let same = old.map(|r| &r.document) == edit.document.as_ref();
            let cost = match (&edit.document, old) {
                (Some(_), Some(row)) if same => row.cost,
                (Some(doc), _) => {
                    let mut cost = Budget::default();
                    cost.measure(&table.model, doc)?;
                    cost
                }
                (None, _) => Budget::default(),
            };
            if let Some(limit) = output_limit {
                charge(&mut output, cost.encoded, limit)?;
            }
            charge(&mut input, cost.encoded, 64 * MIB)?;
            let key = (name.to_owned(), id.to_owned());
            if !seen.insert(key.clone()) {
                return Err(Error::Duplicate);
            }
            if edit.target.is_some() && edit.document.is_some() && old.is_none() {
                return Err(Error::Missing);
            }
            if same {
                continue;
            }
            if let Some(row) = old {
                budget.remove(row.cost);
            }
            changes.insert(
                key,
                edit.document
                    .take()
                    .map(|document| Arc::new(Row { document, cost })),
            );
        }
        // Check the final aggregate independent of delete/insert order.
        for row in changes.values().flatten() {
            budget.add(row.cost, self.limits.rows)?;
        }
        Ok((changes, budget))
    }

    fn check_links(&mut self, old: &Self, changes: &Changes) -> Result<(), Error> {
        for ((collection, id), new) in changes {
            let source = &old.tables[collection];
            let prior = source.rows.get(id.as_str());
            for (field, target) in &source.model.references {
                let from = prior.map(|r| r.text(field));
                let to = new.as_ref().map(|r| r.text(field));
                if from == to {
                    continue;
                }
                let dest = self.tables.get_mut(target).unwrap();
                #[cfg(test)]
                work(|w| {
                    w.links += 1;
                    if Arc::strong_count(&dest.incoming) > 1 {
                        w.incoming_keys += dest.incoming.len();
                    }
                });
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
            }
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

#[cfg(test)]
#[derive(Default, Debug)]
pub(crate) struct Work {
    pub validations: usize,
    pub copies: usize,
    pub tables: usize,
    pub index_handles: usize,
    pub dirty: usize,
    pub row_keys: usize,
    pub index_fields: usize,
    pub bucket_keys: usize,
    pub member_ids: usize,
    pub links: usize,
    pub incoming_keys: usize,
}
#[cfg(test)]
thread_local! {pub(crate) static WORK:std::cell::RefCell<Work>=std::cell::RefCell::default();}
#[cfg(test)]
pub(crate) fn work(f: impl FnOnce(&mut Work)) {
    WORK.with_borrow_mut(f)
}
