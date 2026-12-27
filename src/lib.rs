//! In-memory JSON documents, indexed reads and atomic edits.
#[cfg(any(
    test,
    feature = "client-codec",
    all(
        feature = "local-git",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    )
))]
mod bytes;
#[cfg(feature = "client-codec")]
mod client;
mod edit;
#[cfg(test)]
mod edit_tests;
mod journal;
mod session;
pub use session::*;
mod limits;
#[cfg(any(
    test,
    feature = "client-codec",
    all(
        feature = "local-git",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    )
))]
mod plain;
mod query;
#[cfg(test)]
mod query_tests;
#[cfg(test)]
mod replay;
mod schema;
#[cfg(any(
    test,
    feature = "client-codec",
    all(
        feature = "local-git",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    )
))]
mod serialization;
#[cfg(test)]
mod tests;
mod validation;

pub use edit::{Edit, Outcome, Revision};
pub use limits::Limits;
pub use query::Query;
pub use schema::{Builder, DbSchema, Model, Type};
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
    #[cfg(all(target_os = "linux", feature = "client-codec"))]
    origin: Arc<()>,
    #[cfg(any(
        test,
        feature = "client-codec",
        all(
            feature = "local-git",
            any(target_os = "linux", target_os = "macos", target_os = "windows")
        )
    ))]
    version: u32,
    limits: Limits,
    tables: BTreeMap<String, Table>,
    budget: Budget,
    revision: Revision,
    dirty: BTreeSet<Key>,
}
type Snapshot = Arc<State>;
struct Shared {
    base: Snapshot,
    current: RwLock<Snapshot>,
    writer: Mutex<()>,
}
impl Shared {
    fn snapshot(&self) -> Snapshot {
        self.current.read().unwrap().clone()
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
    #[cfg(any(
        all(any(test, target_os = "linux"), feature = "client-codec"),
        all(
            feature = "local-git",
            any(target_os = "linux", target_os = "macos", target_os = "windows")
        )
    ))]
    fn schema(&self) -> DbSchema {
        DbSchema {
            _version: self.version,
            models: self
                .tables
                .iter()
                .map(|(name, t)| (name.clone(), (*t.model).clone()))
                .collect(),
        }
    }

    fn start(schema: DbSchema, limits: Limits, count: usize) -> Result<Self, Error> {
        limits.validate()?;
        if count > limits.rows {
            return Err(Error::LimitExceeded);
        }
        let mut state = State {
            #[cfg(all(target_os = "linux", feature = "client-codec"))]
            origin: Arc::new(()),
            #[cfg(any(
                test,
                feature = "client-codec",
                all(
                    feature = "local-git",
                    any(target_os = "linux", target_os = "macos", target_os = "windows")
                )
            ))]
            version: schema._version,
            limits,
            tables: BTreeMap::new(),
            budget: Budget::default(),
            revision: Revision::fresh(),
            dirty: BTreeSet::new(),
        };
        for (name, model) in schema.models {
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
}
impl Database {
    fn finish(mut state: State) -> Result<Self, Error> {
        // Check the complete candidate. Each reference contributes one
        // incoming link even if two fields name the same target.
        for table in state.tables.values_mut() {
            table.build_indexes();
        }
        for source in state.tables.keys().cloned().collect::<Vec<_>>() {
            let table = &state.tables[&source];
            let model = table.model.clone();
            let rows = table.rows.clone();
            for (field, target) in &model.references {
                let dest = state.tables.get_mut(target).unwrap();
                let incoming = Arc::make_mut(&mut dest.incoming);
                for row in rows.values() {
                    let id = row.text(field);
                    let (key, _) = dest.rows.get_key_value(id).ok_or(Error::Reference)?;
                    *incoming.entry(key.clone()).or_default() += 1;
                }
            }
        }
        let base = Arc::new(state);
        Ok(Self(Arc::new(Shared {
            current: RwLock::new(base.clone()),
            base,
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
    pub fn dirty_keys(&self) -> Vec<(String, String)> {
        self.0.dirty.iter().cloned().collect()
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

#[cfg(all(
    feature = "local-git",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
mod persistence;
#[cfg(all(
    feature = "local-git",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
pub use persistence::local_git;

#[cfg(all(
    test,
    target_os = "linux",
    feature = "client-codec",
    feature = "local-git"
))]
#[path = "persistence/store/mod.rs"]
mod proof;

#[cfg(all(target_os = "linux", feature = "client-codec"))]
pub mod store;
