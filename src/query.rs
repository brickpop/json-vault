use crate::{Collection, Document, Error, Snapshot, Table, schema::NAME, validation::MIB};
use crate::{Database, Edit, Outcome, Row, Source};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Default, Clone)]
pub(super) struct Bucket {
    ids: Arc<BTreeSet<Arc<str>>>,
    bytes: usize,
}
type Buckets = BTreeMap<Arc<str>, Bucket>;
pub(super) type Indexes = BTreeMap<String, Arc<Buckets>>;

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

impl Table {
    pub(super) fn build_indexes(&mut self) {
        for field in &self.model.indexes {
            let mut buckets = Buckets::new();
            for (id, row) in self.rows.iter() {
                let bucket = buckets.entry(Arc::from(row.text(field))).or_default();
                bucket.bytes += row.cost.encoded;
                Arc::make_mut(&mut bucket.ids).insert(id.clone());
            }
            self.indexes.insert(field.clone(), Arc::new(buckets));
        }
    }

    pub(super) fn update_indexes(&mut self, id: &Arc<str>, old: Option<&Row>, new: Option<&Row>) {
        for (field, index) in &mut self.indexes {
            let before = old.map(|row| row.text(field));
            let after = new.map(|row| row.text(field));
            let removed = old.map_or(0, |r| r.cost.encoded);
            let added = new.map_or(0, |r| r.cost.encoded);
            if before == after && removed == added {
                continue;
            }
            #[cfg(test)]
            crate::edit::work(|w| {
                w.index_fields += 1;
                if Arc::strong_count(index) > 1 {
                    w.bucket_keys += index.len();
                }
            });
            let buckets = Arc::make_mut(index);
            if before == after {
                let bucket = buckets.get_mut(before.unwrap()).unwrap();
                bucket.bytes = bucket.bytes - removed + added;
                continue;
            }
            if let Some(key) = before {
                let bucket = buckets.get_mut(key).unwrap();
                bucket.bytes -= removed;
                bucket.members().remove(id);
                if bucket.ids.is_empty() {
                    buckets.remove(key);
                }
            }
            if let Some(key) = after {
                let bucket = buckets.entry(Arc::from(key)).or_default();
                bucket.bytes += added;
                bucket.members().insert(id.clone());
            }
        }
    }

    pub(super) fn owned(&self, id: &str) -> Option<Document> {
        #[cfg(test)]
        count(Visit::Read);
        let row = self.rows.get(id)?;
        #[cfg(test)]
        count(Visit::Copy);
        #[cfg(test)]
        crate::edit::work(|w| w.copies += 1);
        Some(row.document.clone())
    }
}

/// A selection pinned to the snapshot captured by `find`.
pub struct Query {
    writer: Option<Database>,
    snapshot: Snapshot,
    collection: String,
    predicate: Result<Option<(String, String)>, Error>,
}

impl Collection {
    pub fn find(&self) -> Query {
        Query {
            writer: match &self.0 {
                Source::Live(db) => Some(Database(db.clone())),
                Source::Pinned(_) => None,
            },
            snapshot: self.0.snapshot(),
            collection: self.1.clone(),
            predicate: Ok(None),
        }
    }
}

impl Query {
    pub(super) fn pinned_to(&self, live: &Snapshot) -> bool {
        Arc::ptr_eq(&self.snapshot, live)
    }
    /// Compare one indexed text, date, decimal or reference field by exact UTF-8 bytes.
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
        self.predicate = if field.len() > NAME || value.len() > MIB {
            Err(Error::LimitExceeded)
        } else {
            match self.predicate {
                Ok(None) => Ok(Some((field.to_owned(), value.to_owned()))),
                Err(Error::LimitExceeded) => Err(Error::LimitExceeded),
                _ => Err(Error::UnsupportedQuery),
            }
        };
        self
    }

    /// Return owned documents in ascending ID order or reject the entire selection.
    pub fn collect(self) -> Result<Vec<Document>, Error> {
        let table = &self.snapshot.tables[&self.collection];
        Ok(self
            .matches()?
            .map(|id| table.owned(id).expect("indexed row"))
            .collect())
    }

    /// Transform private copies in ID order and publish all changes together.
    /// Only queries from a live collection can write. Return an error to abort.
    pub fn update_many(
        self,
        mut callback: impl FnMut(&mut Document) -> Result<(), Error>,
    ) -> Result<Outcome, Error> {
        let db = self.writer.as_ref().ok_or(Error::ReadOnly)?;
        db.write(self.snapshot.revision.clone(), |_| {
            self.prepare_update(&mut callback)
        })
    }

    pub(super) fn prepare_update(
        &self,
        mut callback: impl FnMut(&mut Document) -> Result<(), Error>,
    ) -> Result<(crate::edit::Changes, crate::validation::Budget), Error> {
        let table = &self.snapshot.tables[&self.collection];
        // The pinned index keeps membership fixed while the shared
        // preparation loop checks each output before requesting another.
        let edits = self.matches()?.map(|id| {
            let document = table.owned(id).expect("indexed row");
            Edit::transform(&self.collection, id, document, &mut callback)
        });
        self.snapshot
            .prepare(edits, Some(self.snapshot.limits.selection_bytes))
    }

    fn matches(&self) -> Result<impl ExactSizeIterator<Item = &str>, Error> {
        let (field, value) = self
            .predicate
            .as_ref()
            .map_err(|e| *e)?
            .as_ref()
            .ok_or(Error::UnsupportedQuery)?;
        let table = &self.snapshot.tables[&self.collection];
        if !table.model.indexes.contains(field) {
            return Err(Error::UnsupportedQuery);
        }
        if table.model.references.contains_key(field) {
            if value.len() > NAME {
                return Err(Error::LimitExceeded);
            }
            if value.is_empty() {
                return Err(Error::InvalidBound);
            }
        }
        #[cfg(test)]
        count(Visit::Lookup);
        static EMPTY: BTreeSet<Arc<str>> = BTreeSet::new();
        let limits = self.snapshot.limits;
        let ids = match table.indexes[field].get(value.as_str()) {
            None => &EMPTY,
            Some(bucket)
                if bucket.ids.len() > limits.matches || bucket.bytes > limits.selection_bytes =>
            {
                return Err(Error::LimitExceeded);
            }
            Some(bucket) => bucket.ids.as_ref(),
        };
        Ok(ids.iter().map(|id| {
            #[cfg(test)]
            count(Visit::Entry);
            id.as_ref()
        }))
    }
}

impl Bucket {
    fn members(&mut self) -> &mut BTreeSet<Arc<str>> {
        #[cfg(test)]
        if Arc::strong_count(&self.ids) > 1 {
            crate::edit::work(|w| w.member_ids += self.ids.len());
        }
        Arc::make_mut(&mut self.ids)
    }
}
