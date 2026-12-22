//! In-memory loader for typed, synthetic JSON documents.
mod schema;
#[cfg(test)]
mod tests;
mod validation;

pub use schema::{Builder, DbSchema, Model, Type};
use schema::{Definition, NAME};
pub use serde_json::Value as Document;
use std::collections::{BTreeMap, btree_map::Entry};
use std::sync::Arc;
use validation::Budget;

/// Fixed categories keep caller data out of diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Schema,
    Collection,
    Document,
    Duplicate,
    Reference,
    LimitExceeded,
}

struct Table {
    model: Definition,
    rows: BTreeMap<String, Document>,
}
type Snapshot = Arc<BTreeMap<String, Table>>;
pub struct Database(Snapshot);
pub struct View(Snapshot);
pub struct Collection(Snapshot, String);

fn check_id(id: &str) -> Result<(), Error> {
    if id.len() > NAME {
        return Err(Error::LimitExceeded);
    }
    if id.is_empty() {
        return Err(Error::Document);
    }
    Ok(())
}

impl Database {
    /// Validate typed values before publishing any rows. Raw JSON parsing
    /// and duplicate object member detection belong to the input adapter.
    /// Takes an already materialized finite batch. An error still requires
    /// visiting the remaining values to dispose of them without recursion.
    pub fn memory(schema: DbSchema, mut rows: Vec<(&str, Document)>) -> Result<Self, Error> {
        Self::load(schema, &mut rows).inspect_err(|_| {
            for (_, row) in rows {
                validation::discard(row);
            }
        })
    }

    fn load(schema: DbSchema, rows: &mut [(&str, Document)]) -> Result<Self, Error> {
        if rows.len() > validation::ROWS {
            return Err(Error::LimitExceeded);
        }
        let mut tables: BTreeMap<_, _> = schema
            .models
            .into_iter()
            .map(|(name, model)| {
                (
                    name,
                    Table {
                        model,
                        rows: BTreeMap::new(),
                    },
                )
            })
            .collect();
        let mut budget = Budget::default();
        for (collection, row) in rows {
            if collection.len() > NAME {
                return Err(Error::LimitExceeded);
            }
            let table = tables.get_mut(*collection).ok_or(Error::Collection)?;
            let id = budget.validate(&table.model, row)?;
            match table.rows.entry(id.to_owned()) {
                Entry::Vacant(slot) => {
                    slot.insert(std::mem::take(row));
                }
                Entry::Occupied(_) => return Err(Error::Duplicate),
            }
        }
        // References see the complete candidate, independent of input order.
        for table in tables.values() {
            for (field, target) in &table.model.references {
                let targets = &tables[target].rows;
                for row in table.rows.values() {
                    if !targets.contains_key(row[field].as_str().ok_or(Error::Document)?) {
                        return Err(Error::Reference);
                    }
                }
            }
        }
        Ok(Self(Arc::new(tables)))
    }
    pub fn view(&self) -> View {
        View(self.0.clone())
    }
    pub fn collection(&self, name: &str) -> Result<Collection, Error> {
        Collection::open(&self.0, name)
    }
}
impl View {
    pub fn collection(&self, name: &str) -> Result<Collection, Error> {
        Collection::open(&self.0, name)
    }
}
impl Collection {
    fn open(snapshot: &Snapshot, name: &str) -> Result<Self, Error> {
        if name.len() > NAME {
            return Err(Error::LimitExceeded);
        }
        if !snapshot.contains_key(name) {
            return Err(Error::Collection);
        }
        Ok(Self(snapshot.clone(), name.to_owned()))
    }
    pub fn get(&self, id: &str) -> Result<Option<Document>, Error> {
        check_id(id)?;
        Ok(self.0[&self.1].rows.get(id).cloned())
    }
}
