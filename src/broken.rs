use crate::{Document, Edit, Error, View};
use std::collections::BTreeSet;

const MAX_IDS: usize = 1000;

/// Rows to repair. Duplicate field values are never included.
#[derive(Debug, PartialEq, Eq)]
pub enum Broken {
    Reference {
        collection: String,
        id: String,
        target: String,
        missing: String,
    },
    Unique {
        collection: String,
        field: String,
        ids: Vec<String>,
    },
}

impl View {
    /// Diagnose a proposed batch after [Error::Reference] or [Error::Unique].
    /// This can scan all rows with references and every unique index.
    /// Missing targets come first. Each reference counts as one row ID.
    /// Reports at most 1,000 row IDs. Only an oversized first group is split.
    /// After repairing, ask again until the result is empty.
    pub fn broken(&self, edits: Vec<Edit>) -> Result<Vec<Broken>, Error> {
        let (changes, budget) = self.0.prepare(edits.into_iter().map(Ok))?;
        if changes.is_empty() {
            return Ok(vec![]);
        }
        let state = self.0.candidate(&changes, budget)?;
        let mut out = Vec::new();
        // An unchanged row may refer to a target deleted by the batch.
        for (collection, table) in &state.tables {
            let root = &table.model.root;
            if !root.links {
                continue;
            }
            for (id, row) in table.rows.iter() {
                let mut missing = BTreeSet::new();
                root.links(&Document::Null, &row.document, &mut |target, _, to| {
                    let key = to.unwrap();
                    if out.len() + missing.len() < MAX_IDS
                        && !state.tables[target].rows.contains_key(key)
                    {
                        missing.insert((target.to_owned(), key.to_owned()));
                    }
                    Ok(())
                })?;
                for (target, missing) in missing {
                    out.push(Broken::Reference {
                        collection: collection.clone(),
                        id: id.to_string(),
                        target,
                        missing,
                    });
                }
                if out.len() == MAX_IDS {
                    return Ok(out);
                }
            }
        }
        let mut remaining = MAX_IDS - out.len();
        for (collection, table) in &state.tables {
            for field in &table.model.unique {
                for (value, group) in table.indexes[field].iter() {
                    if value.is_none() || group.len() < 2 {
                        continue;
                    }
                    if group.len() > remaining && !out.is_empty() {
                        return Ok(out);
                    }
                    let ids: Vec<_> = group
                        .iter()
                        .take(remaining)
                        .map(ToString::to_string)
                        .collect();
                    remaining -= ids.len();
                    out.push(Broken::Unique {
                        collection: collection.clone(),
                        field: field.clone(),
                        ids,
                    });
                    if remaining == 0 {
                        return Ok(out);
                    }
                }
            }
        }
        Ok(out)
    }
}
