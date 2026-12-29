use crate::{Collection, Document, Error, Snapshot, Table};
use crate::{
    Database, Edit, Outcome, Row,
    validation::{Budget, INDEX_ENTRY_MEMORY, index_key_cost},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::{Excluded, Unbounded},
    sync::{Arc, LazyLock},
};

type Buckets = BTreeMap<Option<Arc<str>>, IdSet>;
pub(super) type Indexes = BTreeMap<String, Arc<Buckets>>;
type IdSet = Arc<BTreeSet<Arc<str>>>;

#[cfg(test)]
thread_local! {
    pub(crate) static VISITS:std::cell::Cell<[usize;4]> = const {std::cell::Cell::new([0;4])};
}

#[cfg(test)]
enum Visit {
    Lookup,
    Entry,
    Read,
    Copy,
}

#[cfg(test)]
fn count(visit: Visit) {
    let mut visits = VISITS.get();
    visits[visit as usize] += 1;
    VISITS.set(visits);
}

#[cfg(test)]
thread_local! {
    pub(crate) static INDEX_BUILD_FIELDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Table {
    pub(super) fn build_indexes(
        &mut self,
        budget: &mut Budget,
        max_memory: usize,
    ) -> Result<(), Error> {
        for field in &self.model.indexes {
            #[cfg(test)]
            INDEX_BUILD_FIELDS.set(INDEX_BUILD_FIELDS.get() + 1);
            let mut buckets = Buckets::new();
            for (id, row) in self.rows.iter() {
                let value = row.text(field);
                let bucket = match buckets.entry(value.map(Arc::from)) {
                    std::collections::btree_map::Entry::Vacant(slot) => {
                        budget.add_memory(index_key_cost(value))?;
                        budget.check_memory(max_memory)?;
                        slot.insert(IdSet::default())
                    }
                    std::collections::btree_map::Entry::Occupied(slot) => slot.into_mut(),
                };
                budget.add_memory(INDEX_ENTRY_MEMORY)?;
                budget.check_memory(max_memory)?;
                Arc::make_mut(bucket).insert(id.clone());
            }
            self.indexes.insert(field.clone(), Arc::new(buckets));
        }
        Ok(())
    }

    pub(super) fn update_indexes(
        &mut self,
        id: &Arc<str>,
        old: Option<&Row>,
        new: Option<&Row>,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        for (field, index) in &mut self.indexes {
            let before = old.map(|row| row.text(field));
            let after = new.map(|row| row.text(field));
            if before == after {
                continue;
            }
            let buckets = Arc::make_mut(index);
            if let Some(key) = before {
                let owned = key.map(Arc::from);
                let bucket = buckets.get_mut(&owned).unwrap();
                Arc::make_mut(bucket).remove(id);
                budget.remove_memory(INDEX_ENTRY_MEMORY);
                if bucket.is_empty() {
                    buckets.remove(&owned);
                    budget.remove_memory(index_key_cost(key));
                }
            }
            if let Some(key) = after {
                let bucket = buckets.entry(key.map(Arc::from)).or_default();
                if bucket.is_empty() {
                    budget.add_memory(index_key_cost(key))?;
                }
                Arc::make_mut(bucket).insert(id.clone());
                budget.add_memory(INDEX_ENTRY_MEMORY)?;
            }
        }
        Ok(())
    }

    pub(super) fn owned(&self, id: &str) -> Option<Document> {
        #[cfg(test)]
        count(Visit::Read);
        let row = self.rows.get(id)?;
        #[cfg(test)]
        count(Visit::Copy);
        Some(row.document.clone())
    }
}

/// A selection from a pinned view.
pub struct Query {
    snapshot: Snapshot,
    collection: String,
    predicate: Result<Option<(String, Option<String>)>, Error>,
    after: Result<Option<String>, Error>,
}

/// A lazy, pinned cursor over owned rows in ID order.
pub struct Rows {
    snapshot: Snapshot,
    collection: String,
    index: Option<IdSet>,
    last: Option<String>,
    done: bool,
}

impl Collection {
    /// Query the snapshot pinned by the view that produced this collection.
    pub fn find(&self) -> Query {
        Query {
            snapshot: self.0.clone(),
            collection: self.1.clone(),
            predicate: Ok(None),
            after: Ok(None),
        }
    }
}

impl Query {
    /// Start after this ID, whether or not that row still exists.
    /// An empty ID leaves the current bound unchanged; a second nonempty bound is refused.
    pub fn after(mut self, id: &str) -> Self {
        if id.is_empty() {
            return self;
        }
        self.after = if self.after == Ok(None) {
            Ok(Some(id.to_owned()))
        } else {
            Err(Error::UnsupportedQuery)
        };
        self
    }

    /// Compare one indexed text, date, decimal or reference field by exact UTF-8 bytes.
    /// An empty reference or a value longer than any stored value matches nothing.
    ///
    /// ```
    /// use json_vault::Collection;
    /// fn select(c: &Collection) { let _ = c.find().where_eq("genre", "Thriller"); }
    /// ```
    /// ```compile_fail,E0308
    /// use json_vault::Collection;
    /// fn select(c: &Collection) { let _ = c.find().where_eq(0, "Thriller"); }
    /// ```
    /// ```compile_fail,E0308
    /// use json_vault::Collection;
    /// fn select(c: &Collection) { let _ = c.find().where_eq("genre", 0); }
    /// ```
    pub fn where_eq(mut self, field: &str, value: &str) -> Self {
        self.predicate = match self.predicate {
            Ok(None) => Ok(Some((field.to_owned(), Some(value.to_owned())))),
            _ => Err(Error::UnsupportedQuery),
        };
        self
    }

    /// Select `null` values from one indexed field.
    pub fn where_null(mut self, field: &str) -> Self {
        self.predicate = match self.predicate {
            Ok(None) => Ok(Some((field.to_owned(), None))),
            _ => Err(Error::UnsupportedQuery),
        };
        self
    }

    /// Return owned documents in ascending ID order or reject the entire result.
    /// Without a filter, list the collection. A result over the configured
    /// byte limit returns no documents. Use `iter` for large lists.
    pub fn collect(self) -> Result<Vec<Document>, Error> {
        let rows = self.iter()?;
        let table = &rows.snapshot.tables[&rows.collection];
        let selection_bytes = rows.snapshot.limits.selection_bytes;
        let mut page = Vec::new();
        let mut bytes = 0usize;
        for id in rows.ids() {
            let row = table.rows.get(id).expect("selected row");
            bytes = bytes
                .checked_add(row.cost.encoded)
                .ok_or(Error::LimitExceeded)?;
            if bytes > selection_bytes {
                return Err(Error::LimitExceeded);
            }
            page.push(id);
        }
        Ok(page
            .into_iter()
            .map(|id| {
                #[cfg(test)]
                count(Visit::Entry);
                table.owned(id).expect("selected row")
            })
            .collect())
    }

    /// Return a lazy cursor with no result limit. Rust's `skip` and `take`
    /// select pages; holding the cursor retains its pinned snapshot.
    pub fn iter(self) -> Result<Rows, Error> {
        let last = self.after.as_ref().map_err(|e| *e)?.clone();
        let index = self.index_ids()?.cloned();
        Ok(Rows {
            snapshot: self.snapshot,
            collection: self.collection,
            index,
            last,
            done: false,
        })
    }

    pub(super) fn prepare_update(
        &self,
        mut callback: impl FnMut(&mut Document) -> Result<(), Error>,
    ) -> Result<(crate::edit::Changes, crate::validation::Budget), Error> {
        if self.after != Ok(None) {
            return Err(Error::UnsupportedQuery);
        }
        let table = &self.snapshot.tables[&self.collection];
        // The pinned index keeps membership fixed while the shared
        // preparation loop checks each output before requesting another.
        let edits = self.matches()?.map(|id| {
            let mut document = table.owned(id).expect("indexed row");
            callback(&mut document)?;
            if document.get(&table.model.id).and_then(Document::as_str) != Some(id) {
                return Err(Error::Document);
            }
            Ok(Edit::put(&self.collection, document))
        });
        self.snapshot.prepare(edits)
    }

    fn index_ids(&self) -> Result<Option<&IdSet>, Error> {
        let Some((field, value)) = self.predicate.as_ref().map_err(|e| *e)? else {
            return Ok(None);
        };
        let table = &self.snapshot.tables[&self.collection];
        if !table.model.indexes.contains(field) {
            return Err(Error::UnsupportedQuery);
        }
        #[cfg(test)]
        count(Visit::Lookup);
        static EMPTY: LazyLock<IdSet> = LazyLock::new(|| Arc::new(BTreeSet::new()));
        Ok(Some(
            table.indexes[field]
                .get(&value.as_ref().map(|value| Arc::from(value.as_str())))
                .unwrap_or_else(|| LazyLock::force(&EMPTY)),
        ))
    }

    fn matches(&self) -> Result<impl Iterator<Item = &str>, Error> {
        let ids = self.index_ids()?.ok_or(Error::UnsupportedQuery)?;
        Ok(ids.iter().map(|id| {
            #[cfg(test)]
            count(Visit::Entry);
            id.as_ref()
        }))
    }
}

impl Database {
    /// Transform the rows selected by a view query as one atomic edit.
    /// Requires one indexed equality or null filter and rejects a nonempty `after` bound. A foreign or
    /// stale query returns `Stale` before calling the callback. `Busy` takes
    /// precedence over `Stale`; neither failure calls the callback. A callback
    /// may have run before a later row fails, but no edits are published.
    pub fn update_many(
        &self,
        query: Query,
        mut callback: impl FnMut(&mut Document) -> Result<(), Error>,
    ) -> Result<Outcome, Error> {
        self.write(query.snapshot.revision.clone(), |_| {
            query.prepare_update(&mut callback)
        })
    }
}

impl Rows {
    fn ids(&self) -> impl Iterator<Item = &str> {
        let start = self.last.as_deref().map_or(Unbounded, Excluded);
        let indexed = self
            .index
            .as_ref()
            .filter(|_| !self.done)
            .into_iter()
            .flat_map(move |ids| ids.range::<str, _>((start, Unbounded)).map(AsRef::as_ref));
        let all = (self.index.is_none() && !self.done)
            .then(|| &self.snapshot.tables[&self.collection].rows)
            .into_iter()
            .flat_map(move |rows| {
                rows.range::<str, _>((start, Unbounded))
                    .map(|(id, _)| id.as_ref())
            });
        indexed.chain(all)
    }
}

impl Iterator for Rows {
    type Item = Document;

    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let Some(id) = self.ids().nth(n).map(str::to_owned) else {
            self.done = true;
            return None;
        };
        self.last = Some(id.clone());
        #[cfg(test)]
        count(Visit::Entry);
        self.snapshot.tables[&self.collection].owned(&id)
    }

    fn count(self) -> usize {
        self.ids().count()
    }
}
