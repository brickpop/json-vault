use crate::{Collection, Document, Error, Snapshot, Table, schema::NAME, validation::MIB};
use crate::{Database, Edit, Outcome, Row, Source};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::{Excluded, Unbounded},
    sync::{Arc, LazyLock},
};

#[derive(Default, Clone)]
pub(super) struct Bucket {
    ids: IdSet,
    bytes: usize,
}
type Buckets = BTreeMap<Arc<str>, Bucket>;
pub(super) type Indexes = BTreeMap<String, Arc<Buckets>>;
type IdSet = Arc<BTreeSet<Arc<str>>>;

struct IndexHit<'a> {
    ids: &'a IdSet,
    bytes: usize,
}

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
    pub fn find(&self) -> Query {
        Query {
            writer: match &self.0 {
                Source::Live(db) => Some(Database(db.clone())),
                Source::Pinned(_) => None,
            },
            snapshot: self.0.snapshot(),
            collection: self.1.clone(),
            predicate: Ok(None),
            after: Ok(None),
        }
    }
}

impl Query {
    /// Start after this ID, whether or not that row still exists.
    pub fn after(mut self, id: &str) -> Self {
        self.after = if id.len() > NAME || self.after == Err(Error::LimitExceeded) {
            Err(Error::LimitExceeded)
        } else if id.is_empty() {
            Err(Error::InvalidBound)
        } else if self.after.is_ok_and(|value| value.is_none()) {
            Ok(Some(id.to_owned()))
        } else {
            Err(Error::UnsupportedQuery)
        };
        self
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

    /// Return owned documents in ascending ID order or reject the entire result.
    /// Without a filter, list the collection. A result over the configured
    /// count or byte limit returns no documents. Use `iter` for large lists.
    pub fn collect(self) -> Result<Vec<Document>, Error> {
        let rows = self.iter()?;
        let table = &rows.snapshot.tables[&rows.collection];
        let limits = rows.snapshot.limits;
        let mut page = Vec::new();
        let mut bytes = 0usize;
        for id in rows.ids() {
            if page.len() == limits.matches {
                return Err(Error::LimitExceeded);
            }
            let row = table.rows.get(id).expect("selected row");
            bytes = bytes
                .checked_add(row.cost.encoded)
                .ok_or(Error::LimitExceeded)?;
            if bytes > limits.selection_bytes {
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
        let index = self.index_ids()?.map(|hit| hit.ids.clone());
        Ok(Rows {
            snapshot: self.snapshot,
            collection: self.collection,
            index,
            last,
            done: false,
        })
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
        if self.after != Ok(None) {
            return Err(Error::UnsupportedQuery);
        }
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

    fn index_ids(&self) -> Result<Option<IndexHit<'_>>, Error> {
        let Some((field, value)) = self.predicate.as_ref().map_err(|e| *e)? else {
            return Ok(None);
        };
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
        static EMPTY: LazyLock<IdSet> = LazyLock::new(|| Arc::new(BTreeSet::new()));
        Ok(Some(match table.indexes[field].get(value.as_str()) {
            None => IndexHit {
                ids: LazyLock::force(&EMPTY),
                bytes: 0,
            },
            Some(bucket) => IndexHit {
                ids: &bucket.ids,
                bytes: bucket.bytes,
            },
        }))
    }

    fn matches(&self) -> Result<impl ExactSizeIterator<Item = &str>, Error> {
        let hit = self.index_ids()?.ok_or(Error::UnsupportedQuery)?;
        let limits = self.snapshot.limits;
        if hit.ids.len() > limits.matches || hit.bytes > limits.selection_bytes {
            return Err(Error::LimitExceeded);
        }
        Ok(hit.ids.iter().map(|id| {
            #[cfg(test)]
            count(Visit::Entry);
            id.as_ref()
        }))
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

impl Bucket {
    fn members(&mut self) -> &mut BTreeSet<Arc<str>> {
        #[cfg(test)]
        if Arc::strong_count(&self.ids) > 1 {
            crate::edit::work(|w| w.member_ids += self.ids.len());
        }
        Arc::make_mut(&mut self.ids)
    }
}
