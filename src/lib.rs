//! In-memory JSON documents, indexed reads, atomic edits and native Git vaults.
#[cfg(not(target_arch = "wasm32"))]
mod codec;
mod edit;
#[cfg(test)]
mod edit_tests;
#[cfg(not(target_arch = "wasm32"))]
mod files;
#[cfg(not(target_arch = "wasm32"))]
mod git;
mod limits;
mod query;
#[cfg(test)]
mod query_tests;
mod schema;
#[cfg(not(target_arch = "wasm32"))]
mod serialization;
#[cfg(test)]
mod tests;
mod typed;
mod validation;
#[cfg(not(target_arch = "wasm32"))]
mod vault;
#[cfg(not(target_arch = "wasm32"))]
pub use git::CommitId;
#[cfg(not(target_arch = "wasm32"))]
pub use vault::{Access, Author, Change, ObjectFormat, Options, Vault, VaultError};

pub use edit::{Edit, Outcome, Revision};
pub use limits::Limits;
pub use query::{Query, Rows};
pub use schema::{Builder, DbSchema, Model, ModelChanges, Predecessor, Restatement, Type, Version};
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
    LimitExceeded,
    InvalidLimits,
    UnsupportedQuery,
    InvalidBound,
    Stale,
    Busy,
    Missing,
    ReadOnly,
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
            Self::Reference => "Missing referenced row",
            Self::LimitExceeded => "Limit exceeded",
            Self::InvalidLimits => "Invalid limits",
            Self::UnsupportedQuery => "Unsupported query",
            Self::InvalidBound => "Invalid query bound",
            Self::Stale => "Stale revision",
            Self::Busy => "Writer busy",
            Self::Missing => "Row missing",
            Self::ReadOnly => "Read-only view",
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
    #[cfg(not(target_arch = "wasm32"))]
    version: u32,
    #[cfg(not(target_arch = "wasm32"))]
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
enum Source {
    Live(Arc<Shared>),
    Pinned(Snapshot),
}
pub struct Collection(Source, String);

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
    pub fn memory(schema: DbSchema, rows: Vec<(&str, Document)>) -> Result<Self, Error> {
        Self::memory_with_limits(schema, rows, Limits::default())
    }

    /// Pin the caller's limits for this database and all its views.
    /// Invalid settings return Error::InvalidLimits before row validation.
    pub fn memory_with_limits(
        schema: DbSchema,
        mut rows: Vec<(&str, Document)>,
        limits: Limits,
    ) -> Result<Self, Error> {
        Self::load(schema, &mut rows, limits).inspect_err(|_| {
            for (_, row) in rows {
                validation::discard(row);
            }
        })
    }

    fn load(
        schema: DbSchema,
        rows: &mut [(&str, Document)],
        limits: Limits,
    ) -> Result<Self, Error> {
        let mut state = State::start(schema, limits, rows.len())?;
        for (collection, row) in rows {
            state.insert(collection, row)?;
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
            #[cfg(not(target_arch = "wasm32"))]
            version: schema.version,
            #[cfg(not(target_arch = "wasm32"))]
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
        if collection.len() > NAME {
            return Err(Error::LimitExceeded);
        }
        let table = self.tables.get_mut(collection).ok_or(Error::Collection)?;
        let (id, cost) = self.budget.validate(&table.model, row, self.limits.rows)?;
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
            for (field, target) in &model.references {
                let dest = self.tables.get_mut(target).unwrap();
                let incoming = Arc::make_mut(&mut dest.incoming);
                for row in rows.values() {
                    let id = row.text(field);
                    let (key, _) = dest.rows.get_key_value(id).ok_or(Error::Reference)?;
                    *incoming.entry(key.clone()).or_default() += 1;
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
            table.build_indexes();
        }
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
    pub fn collection(&self, name: &str) -> Result<Collection, Error> {
        Collection::open(Source::Live(self.0.clone()), name)
    }
}
impl Row {
    fn text(&self, key: &str) -> &str {
        self.document[key].as_str().expect("validated text field")
    }
}
impl View {
    pub fn collection(&self, name: &str) -> Result<Collection, Error> {
        Collection::open(Source::Pinned(self.0.clone()), name)
    }
    pub fn revision(&self) -> Revision {
        self.0.revision.clone()
    }
}
impl Source {
    fn snapshot(&self) -> Snapshot {
        match self {
            Self::Live(shared) => shared.snapshot(),
            Self::Pinned(state) => state.clone(),
        }
    }
}
impl Collection {
    fn open(source: Source, name: &str) -> Result<Self, Error> {
        if name.len() > NAME {
            return Err(Error::LimitExceeded);
        }
        if !source.snapshot().tables.contains_key(name) {
            return Err(Error::Collection);
        }
        Ok(Self(source, name.to_owned()))
    }
    pub fn get(&self, id: &str) -> Result<Option<Document>, Error> {
        check_id(id)?;
        Ok(self.0.snapshot().tables[&self.1].owned(id))
    }
}
