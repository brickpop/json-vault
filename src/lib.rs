//! In-memory JSON documents, indexed reads, atomic edits and native Git vaults.
#![doc = include_str!("../examples.md")]
mod broken;
#[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
mod codec;
#[cfg(test)]
#[path = "../tests/corruption/mutate.rs"]
mod corrupt_mutate;
pub use broken::Broken;
mod edit;
#[cfg(test)]
mod edit_tests;
#[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
mod files;
#[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
#[cfg_attr(target_arch = "wasm32", path = "git/browser.rs")]
mod git;
mod limits;
mod query;
#[cfg(test)]
mod query_tests;
mod schema;
#[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
mod serialization;
#[cfg(test)]
mod tests;
mod typed;
mod validation;
#[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
mod vault;
#[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
pub use git::CommitId;
#[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
pub use vault::{Access, Options, VaultError};
#[cfg(not(target_arch = "wasm32"))]
pub use vault::{ObjectFormat, Vault};

pub use edit::{Edit, Outcome, Revision};
pub use limits::Limits;
pub use query::{Query, Rows};
pub use schema::{Builder, DbSchema, Model, ModelChanges, Predecessor, Type, Version};
use schema::{Definition, NAME};
pub use serde_json::Value as Document;
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::sync::{Arc, Mutex, RwLock};
use validation::Budget;

/// Fixed categories keep caller data out of diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Schema,
    Collection,
    Document,
    Duplicate,
    Reference,
    Unique,
    LimitExceeded,
    InvalidLimits,
    UnsupportedQuery,
    Stale,
    Busy,
    Missing,
    /// Trusted, static application label. Never include a document value.
    Callback(&'static str),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Schema => "Invalid schema",
            Self::Collection => "Unknown collection",
            Self::Document => "Invalid document",
            Self::Duplicate => "Duplicate key",
            Self::Unique => "Value already used",
            Self::Reference => "Missing referenced row",
            Self::LimitExceeded => "Limit exceeded",
            Self::InvalidLimits => "Invalid limits",
            Self::UnsupportedQuery => "Unsupported query",
            Self::Stale => "Stale revision",
            Self::Busy => "Writer busy",
            Self::Missing => "Row missing",
            Self::Callback(label) => label,
        })
    }
}
impl std::error::Error for Error {}

struct Row {
    document: Document,
    cost: Budget,
}
#[derive(Clone)]
struct Table {
    model: Arc<Definition>,
    rows: Arc<BTreeMap<Arc<str>, Arc<Row>>>,
    incoming: Arc<BTreeMap<Arc<str>, usize>>,
    indexes: query::Indexes,
}

type Key = (String, String);
#[derive(Clone)]
struct State {
    #[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
    version: u32,
    #[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
    binding: String,
    limits: Limits,
    tables: BTreeMap<String, Table>,
    budget: Budget,
    revision: Revision,
    dirty: BTreeSet<Key>,
}
type Snapshot = Arc<State>;
struct Versions {
    base: Snapshot,
    live: Snapshot,
}
struct Shared {
    versions: RwLock<Versions>,
    writer: Mutex<()>,
}
impl Shared {
    fn snapshot(&self) -> Snapshot {
        self.versions.read().unwrap().live.clone()
    }
}

pub struct Database(Arc<Shared>);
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
    /// Takes an already materialized finite batch.
    pub fn memory(schema: DbSchema, rows: Vec<(&str, Document)>) -> Result<Self, Error> {
        Self::memory_with_limits(schema, rows, Limits::default())
    }

    /// Pin the caller's limits for this database and all its views.
    /// Invalid settings return Error::InvalidLimits before row validation.
    pub fn memory_with_limits(
        schema: DbSchema,
        rows: Vec<(&str, Document)>,
        limits: Limits,
    ) -> Result<Self, Error> {
        let mut state = State::start(schema, limits, rows.len())?;
        for (collection, mut row) in rows {
            state.insert(collection, &mut row)?;
        }
        Self::finish(state)
    }
}

impl State {
    fn start(schema: DbSchema, limits: Limits, count: usize) -> Result<Self, Error> {
        limits.validate()?;
        if count > limits.rows {
            return Err(Error::LimitExceeded);
        }
        let mut state = State {
            #[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
            version: schema.version,
            #[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
            binding: schema.binding,
            limits,
            tables: BTreeMap::new(),
            budget: Budget::default(),
            revision: Revision::fresh(),
            dirty: BTreeSet::new(),
        };
        for (name, model) in Arc::unwrap_or_clone(schema.models) {
            state.tables.insert(
                name,
                Table {
                    model: Arc::new(model),
                    rows: Arc::default(),
                    incoming: Arc::default(),
                    indexes: BTreeMap::new(),
                },
            );
        }
        Ok(state)
    }
    fn insert(&mut self, collection: &str, row: &mut Document) -> Result<Arc<str>, Error> {
        let table = self.tables.get_mut(collection).ok_or(Error::Collection)?;
        let (id, cost) = self.budget.validate(
            &table.model,
            row,
            self.limits.rows,
            self.limits.memory_bytes,
        )?;
        let id: Arc<str> = Arc::from(id);
        match Arc::make_mut(&mut table.rows).entry(id.clone()) {
            Entry::Vacant(slot) => {
                slot.insert(Arc::new(Row {
                    document: row.take(),
                    cost,
                }));
            }
            Entry::Occupied(_) => return Err(Error::Duplicate),
        }

        Ok(id)
    }
    fn link(&mut self) -> Result<(), Error> {
        for source in self.tables.keys().cloned().collect::<Vec<_>>() {
            let table = &self.tables[&source];
            let model = table.model.clone();
            let rows = table.rows.clone();
            for row in rows.values() {
                model
                    .root
                    .links(&Document::Null, &row.document, &mut |target, _, to| {
                        let dest = self.tables.get_mut(target).unwrap();
                        let (key, _) = dest
                            .rows
                            .get_key_value(to.unwrap())
                            .ok_or(Error::Reference)?;
                        *Arc::make_mut(&mut dest.incoming)
                            .entry(key.clone())
                            .or_default() += 1;
                        Ok(())
                    })?;
            }
        }
        // Intermediate versions have no indexes yet. Borrow one field at a time.
        for table in self.tables.values() {
            for field in &table.model.unique {
                let mut seen = BTreeSet::new();
                for value in table.rows.values().filter_map(|row| row.text(field)) {
                    if !seen.insert(value) {
                        return Err(Error::Unique);
                    }
                }
            }
        }
        Ok(())
    }
}
impl Database {
    fn finish(mut state: State) -> Result<Self, Error> {
        // Check the complete candidate. Each reference contributes one
        // incoming link even if two fields name the same target.
        for table in state.tables.values_mut() {
            table.build_indexes(&mut state.budget, state.limits.memory_bytes)?;
        }
        state.budget.check_memory(state.limits.memory_bytes)?;
        state.link()?;
        let base = Arc::new(state);
        Ok(Self(Arc::new(Shared {
            versions: RwLock::new(Versions {
                live: base.clone(),
                base,
            }),
            writer: Mutex::new(()),
        })))
    }
    pub fn view(&self) -> View {
        View(self.0.snapshot())
    }
}
impl Row {
    fn text(&self, key: &str) -> Option<&str> {
        self.document[key].as_str()
    }
}
impl View {
    pub fn collection(&self, name: &str) -> Result<Collection, Error> {
        Collection::open(self.0.clone(), name)
    }
    pub fn revision(&self) -> Revision {
        self.0.revision.clone()
    }
}
impl Collection {
    fn open(snapshot: Snapshot, name: &str) -> Result<Self, Error> {
        if !snapshot.tables.contains_key(name) {
            return Err(Error::Collection);
        }
        Ok(Self(snapshot, name.to_owned()))
    }
    pub fn get(&self, id: &str) -> Result<Option<Document>, Error> {
        Ok(self.0.tables[&self.1].owned(id))
    }
}

#[cfg(feature = "remote")]
pub use git::remote::Remote;

#[cfg(feature = "remote")]
mod merge;
#[cfg(feature = "remote")]
pub use merge::RowConflict;
#[cfg(feature = "remote")]
pub use vault::Incoming;

#[cfg(all(feature = "remote", target_arch = "wasm32"))]
pub use vault::RemoteVault;
