use crate::{Collection, Document, Error, Snapshot, Table, schema::NAME, validation::MIB};
use std::collections::BTreeMap;

const MATCHES: usize = 10_000;

#[derive(Default)]
pub(super) struct Bucket {
    ids: Vec<String>,
    bytes: usize,
}
pub(super) type Indexes = BTreeMap<String, BTreeMap<String, Bucket>>;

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
            let buckets = self.indexes.entry(field.clone()).or_default();
            // The primary map visits each ID once, in UTF-8 order. Each
            // bucket's byte sum is bounded by the validated snapshot total.
            for (id, row) in &self.rows {
                let value = row.document[field].as_str().expect("validated text index");
                let bucket = buckets.entry(value.to_owned()).or_default();
                bucket.bytes += row.bytes;
                bucket.ids.push(id.clone());
            }
        }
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

/// A selection pinned to the snapshot captured by `find`.
pub struct Query {
    snapshot: Snapshot,
    collection: String,
    predicate: Result<Option<(String, String)>, Error>,
}

impl Collection {
    pub fn find(&self) -> Query {
        Query {
            snapshot: self.0.clone(),
            collection: self.1.clone(),
            predicate: Ok(None),
        }
    }
}

impl Query {
    /// Compare one indexed text field or reference by exact UTF-8 bytes.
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
        let (field, value) = self.predicate?.ok_or(Error::UnsupportedQuery)?;
        let table = &self.snapshot[&self.collection];
        if !table.model.indexes.contains(&field) {
            return Err(Error::UnsupportedQuery);
        }
        if table.model.references.contains_key(&field) {
            if value.len() > NAME {
                return Err(Error::LimitExceeded);
            }
            if value.is_empty() {
                return Err(Error::InvalidBound);
            }
        }
        #[cfg(test)]
        count(Visit::Lookup);
        let Some(bucket) = table.indexes[&field].get(&value) else {
            return Ok(Vec::new());
        };
        if bucket.ids.len() > MATCHES || bucket.bytes > 8 * MIB {
            return Err(Error::LimitExceeded);
        }
        Ok(bucket
            .ids
            .iter()
            .map(|id| {
                #[cfg(test)]
                count(Visit::Entry);
                table.owned(id).expect("indexed row")
            })
            .collect())
    }
}
