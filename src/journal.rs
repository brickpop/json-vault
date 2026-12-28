//! Validated, ordered edits. Only the small headers change when a prefix settles.
use crate::{
    Document, Error,
    edit::Changes,
    validation::{MIB, charge},
};
#[cfg(any(test, all(target_os = "linux", feature = "client-codec")))]
use crate::{Edit, Snapshot};
use std::sync::Arc;

pub(crate) const BYTES: usize = 256 * MIB;

#[derive(Clone, PartialEq)]
pub(super) enum Delta {
    Put(String, Document),
    Delete(String, String),
}

#[derive(Clone, PartialEq)]
pub(crate) struct Batch {
    pub sequence: u64,
    pub bytes: usize,
    pub ops: Arc<Vec<Delta>>,
}
pub(crate) fn entry(name: &str, id: &str, row: Option<&Arc<crate::Row>>) -> Delta {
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

impl Batch {
    pub fn prepare(count: usize, prior: usize, changes: &Changes) -> Result<Self, Error> {
        let sequence = u64::try_from(count)
            .ok()
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::LimitExceeded)?;
        let bytes = charged(prior, changes)? - prior;
        let mut ops = Vec::new();
        ops.try_reserve_exact(changes.len())
            .map_err(|_| Error::LimitExceeded)?;
        for ((name, id), row) in changes {
            ops.push(entry(name, id, row.as_ref()));
        }

        Ok(Self {
            sequence,
            bytes,
            ops: Arc::new(ops),
        })
    }
}

#[cfg(any(test, all(target_os = "linux", feature = "client-codec")))]
pub(crate) fn replay<'a>(
    base: &Snapshot,
    batches: impl Iterator<Item = &'a Batch>,
    expected: usize,
) -> Result<Snapshot, Error> {
    let mut state = base.clone();
    let mut total = 0;
    for (index, batch) in batches.enumerate() {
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
        let next = charged(total, &changes)?;
        if next - total != batch.bytes {
            return Err(Error::Document);
        }
        total = next;
    }

    if total != expected {
        return Err(Error::Document);
    }
    Ok(state)
}
