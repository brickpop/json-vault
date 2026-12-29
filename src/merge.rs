//! Whole-row comparison of three snapshots already at the same schema.
use crate::{Document, Edit, Key, Snapshot, State};
use std::collections::BTreeSet;

/// A row changed differently on both sides. A missing row is represented by None.
#[derive(Debug, PartialEq, Eq)]
pub struct RowConflict {
    pub collection: String,
    pub id: String,
    pub base: Option<Document>,
    pub local: Option<Document>,
    pub remote: Option<Document>,
}

pub(crate) struct Comparison {
    base: Snapshot,
    pub local: Snapshot,
    automatic: BTreeSet<Key>,
    conflicts: BTreeSet<Key>,
}

impl Comparison {
    pub fn new(base: Snapshot, local: Snapshot, remote: &State) -> Self {
        let mut automatic = BTreeSet::new();
        let mut conflicts = BTreeSet::new();
        for (name, table) in &remote.tables {
            let old = &base.tables[name].rows;
            let ids = old
                .keys()
                .chain(table.rows.keys().filter(|id| !old.contains_key(*id)));
            for id in ids {
                let before = old.get(id).map(|r| &r.document);
                let theirs = table.rows.get(id).map(|r| &r.document);
                if before == theirs {
                    continue;
                }
                let mine = local.tables[name].rows.get(id).map(|r| &r.document);
                if mine != theirs {
                    let keys = if mine == before {
                        &mut automatic
                    } else {
                        &mut conflicts
                    };
                    keys.insert((name.clone(), id.to_string()));
                }
            }
        }
        Self {
            base,
            local,
            automatic,
            conflicts,
        }
    }
    pub fn changes(&self, remote: &State) -> Vec<Edit> {
        self.automatic.iter().map(|k| remote.edit(k)).collect()
    }
    pub fn conflicts(&self, remote: &State) -> Vec<RowConflict> {
        self.conflicts
            .iter()
            .map(|key| RowConflict {
                collection: key.0.clone(),
                id: key.1.clone(),
                base: self.base.document(key).cloned(),
                local: self.local.document(key).cloned(),
                remote: remote.document(key).cloned(),
            })
            .collect()
    }
    pub fn batch(&self, remote: &State, mut edits: Vec<Edit>) -> Option<Vec<Edit>> {
        let mut missing = self.conflicts.clone();
        let mut automatic = self.automatic.clone();
        for edit in &edits {
            if let Ok(key) = edit.key(&self.local) {
                if matches!(edit, Edit::Update { .. })
                    && (self.automatic.contains(&key) || self.conflicts.contains(&key))
                {
                    return None;
                }
                missing.remove(&key);
                automatic.remove(&key);
            }
        }
        if !missing.is_empty() {
            return None;
        }
        edits.extend(automatic.iter().map(|key| remote.edit(key)));
        Some(edits)
    }
}

impl State {
    pub(crate) fn same_rows(&self, other: &Self) -> bool {
        self.tables.iter().all(|(name, table)| {
            let rows = &other.tables[name].rows;
            table.rows.len() == rows.len()
                && table
                    .rows
                    .iter()
                    .zip(rows.iter())
                    .all(|((id, a), (key, b))| id == key && a.document == b.document)
        })
    }
}
