use crate::Error::{self, LimitExceeded, Schema};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(crate) const NAME: usize = 256;
const NODES: usize = 4096;
const WIDTH: usize = 256;
const DEPTH: usize = 8;

// Collection names become file stems on every supported desktop.
pub(crate) fn check_collection(s: &str) -> Result<(), Error> {
    if s.len() > 64 {
        return Err(LimitExceeded);
    }
    if s.is_empty()
        || !s
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
        || matches!(s, "con" | "prn" | "aux" | "nul")
        || matches!(
            s.as_bytes(),
            [b'c', b'o', b'm', b'0'..=b'9'] | [b'l', b'p', b't', b'0'..=b'9']
        )
    {
        return Err(Schema);
    }
    Ok(())
}

fn name(s: &str) -> Result<String, Error> {
    if s.len() > NAME {
        return Err(LimitExceeded);
    }
    if s.is_empty() {
        return Err(Schema);
    }
    Ok(s.to_owned())
}

// The fluent builders keep the first failure until build(). Check shape
// before linking another subtree so even rejected shapes drop at bounded depth.
#[cfg_attr(test, derive(Clone))]
pub struct Type(Result<Shape, Error>);
#[derive(Clone, PartialEq)]
pub(crate) struct Shape {
    pub kind: Kind,
    pub optional: bool,
    nodes: usize,
    depth: usize,
}
#[derive(Clone, PartialEq)]
pub(crate) enum Kind {
    Text,
    Integer,
    Boolean,
    Date,
    Decimal,
    Array(Box<Shape>),
    Object(BTreeMap<String, Shape>),
}

impl Shape {
    const fn new(kind: Kind) -> Self {
        Self {
            kind,
            optional: false,
            nodes: 1,
            depth: 1,
        }
    }
    fn include(&mut self, field: &Shape) -> Result<(), Error> {
        self.nodes += field.nodes;
        self.depth = self.depth.max(field.depth + 1);
        if self.depth > DEPTH || self.nodes > NODES {
            return Err(LimitExceeded);
        }
        Ok(())
    }
    fn insert(&mut self, key: &str, field: Type, optional: bool) -> Result<(), Error> {
        let mut field = field.0?;
        field.optional = optional;
        self.include(&field)?;
        let Kind::Object(fields) = &mut self.kind else {
            return Err(Schema);
        };
        if fields.len() >= WIDTH {
            return Err(LimitExceeded);
        }
        if fields.insert(name(key)?, field).is_some() {
            return Err(Schema);
        }
        Ok(())
    }
}

#[allow(non_upper_case_globals)]
impl Type {
    pub const Text: Self = Self(Ok(Shape::new(Kind::Text)));
    /// Signed 64-bit JSON integer, excluding a lexical `-0`.
    pub const Integer: Self = Self(Ok(Shape::new(Kind::Integer)));
    pub const Boolean: Self = Self(Ok(Shape::new(Kind::Boolean)));
    /// Exact `YYYY-MM-DD` text for a valid date from year 0001 onward.
    pub const Date: Self = Self(Ok(Shape::new(Kind::Date)));
    /// Decimal text with an optional minus and an optional fractional part.
    /// The whole part has no leading zero except `0`; a fraction has digits.
    /// Exponents, a leading plus and negative zero are refused. Trailing zeroes
    /// are preserved, so `1.5` and `1.50` query differently.
    pub const Decimal: Self = Self(Ok(Shape::new(Kind::Decimal)));
    pub fn closed_object() -> Self {
        Self(Ok(Shape::new(Kind::Object(BTreeMap::new()))))
    }
    pub fn array(item: Self) -> Self {
        Self(item.0.and_then(|item| {
            if item.depth >= DEPTH || item.nodes >= NODES {
                return Err(LimitExceeded);
            }
            Ok(Shape {
                depth: item.depth + 1,
                nodes: item.nodes + 1,
                optional: false,
                kind: Kind::Array(Box::new(item)),
            })
        }))
    }
    pub fn required(self, key: &str, field: Self) -> Self {
        Self(self.0.and_then(|mut s| {
            s.insert(key, field, false)?;
            Ok(s)
        }))
    }
    /// Declare a field that stores a value of this type or `null`.
    pub fn optional(self, key: &str, field: Self) -> Self {
        Self(self.0.and_then(|mut s| {
            s.insert(key, field, true)?;
            Ok(s)
        }))
    }
}

/// A closed collection of required and optional fields. Every row contains exactly the declared
/// keys. Optional fields may hold `null`; missing fields are refused.
/// Keys are at most 256 UTF-8 bytes; the primary key must be text.
/// Indexes apply only to top-level text, date, decimal or reference fields.
pub struct Model(Result<Definition, Error>);
#[derive(Clone, PartialEq)]
pub(crate) struct Definition {
    collection: String,
    pub root: Shape,
    pub id: String,
    pub references: BTreeMap<String, String>,
    pub indexes: BTreeSet<String>,
}

impl Model {
    /// Use 1 to 64 bytes: lowercase ASCII letters, digits, `_` or `-`.
    /// The device names `con`, `prn`, `aux`, `nul`, `com0`–`com9` and
    /// `lpt0`–`lpt9` are reserved.
    pub fn closed(collection: &str) -> Self {
        Self(check_collection(collection).map(|()| Definition {
            collection: collection.to_owned(),
            root: Shape::new(Kind::Object(BTreeMap::new())),
            id: String::new(),
            references: BTreeMap::new(),
            indexes: BTreeSet::new(),
        }))
    }
    fn change(self, f: impl FnOnce(&mut Definition) -> Result<(), Error>) -> Self {
        Self(self.0.and_then(|mut d| {
            f(&mut d)?;
            Ok(d)
        }))
    }
    /// Declare the required text ID; each model has exactly one primary key.
    pub fn primary_key(self, key: &str, field: Type) -> Self {
        self.change(|d| {
            if !d.id.is_empty() || !matches!(field.0.as_ref().map_err(|e| *e)?.kind, Kind::Text) {
                return Err(Schema);
            }
            d.id = name(key)?;
            d.root.insert(key, field, false)
        })
    }
    pub fn required(self, key: &str, field: Type) -> Self {
        self.change(|d| d.root.insert(key, field, false))
    }
    /// Declare a field that stores a value of its type or `null`.
    pub fn optional(self, key: &str, field: Type) -> Self {
        self.change(|d| d.root.insert(key, field, true))
    }
    pub fn required_reference(self, key: &str, target: &str) -> Self {
        self.change(|d| {
            d.root.insert(key, Type::Text, false)?;
            check_collection(target)?;
            d.references.insert(name(key)?, target.to_owned());
            Ok(())
        })
    }
    /// Declare a reference that may be `null`.
    pub fn optional_reference(self, key: &str, target: &str) -> Self {
        self.change(|d| {
            d.root.insert(key, Type::Text, true)?;
            check_collection(target)?;
            d.references.insert(name(key)?, target.to_owned());
            Ok(())
        })
    }
    /// Index a top-level text, date, decimal or reference field for equality queries.
    pub fn index(self, key: &str) -> Self {
        self.change(|d| {
            if d.indexes.len() >= 16 {
                return Err(LimitExceeded);
            }
            if !d.indexes.insert(name(key)?) {
                return Err(Schema);
            }
            Ok(())
        })
    }
}

/// Complete models and their shared upgrade history.
#[derive(Clone)]
pub struct DbSchema {
    pub(crate) previous: Option<Arc<(DbSchema, chain::Migration)>>,
    #[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
    pub(crate) binding: String,
    pub(crate) version: u32,
    pub(crate) models: Arc<BTreeMap<String, Definition>>,
}
pub struct Builder {
    schema: Result<DbSchema, Error>,
    nodes: usize,
}
impl DbSchema {
    /// Start a new chain at a positive version, normally 1.
    #[allow(clippy::new_ret_no_self)]
    pub fn new(version: u32) -> Builder {
        Builder {
            schema: if version == 0 {
                Err(Schema)
            } else {
                Ok(Self {
                    version,
                    previous: None,
                    #[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
                    binding: String::new(),
                    models: Arc::default(),
                })
            },
            nodes: 0,
        }
    }
}
impl Builder {
    /// Add a complete model under an unused collection name.
    pub fn add_model(mut self, model: Model) -> Self {
        self.schema = self.schema.and_then(|mut db| {
            let model = model.0?;
            self.nodes += model.root.nodes;
            if self.nodes > NODES {
                return Err(LimitExceeded);
            }
            if Arc::make_mut(&mut db.models)
                .insert(model.collection.clone(), model)
                .is_some()
            {
                return Err(Schema);
            }
            Ok(db)
        });
        self
    }
    /// Validate the complete first version, including references and indexes.
    pub fn build(self) -> Result<DbSchema, Error> {
        self.finish(None)
    }
    fn finish(self, previous: Option<(DbSchema, chain::Migration)>) -> Result<DbSchema, Error> {
        let mut db = self.schema?;
        if db.models.is_empty() {
            return Err(Schema);
        }
        for model in db.models.values() {
            let Kind::Object(fields) = &model.root.kind else {
                return Err(Schema);
            };
            if model.id.is_empty()
                || model
                    .references
                    .values()
                    .any(|target| !db.models.contains_key(target))
                || model.indexes.iter().any(|key| {
                    !matches!(
                        fields.get(key).map(|f| &f.kind),
                        Some(Kind::Text | Kind::Date | Kind::Decimal)
                    )
                })
            {
                return Err(Schema);
            }
        }
        db.previous = previous.map(Arc::new);
        #[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
        {
            db.binding = crate::serialization::fingerprint(&db);
        }
        Ok(db)
    }
}

mod chain;
#[cfg(any(not(target_arch = "wasm32"), feature = "remote"))]
pub(crate) use chain::Migration;

pub use chain::{ModelChanges, Predecessor, Version};
