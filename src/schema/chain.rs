use super::*;
use crate::Document;

type Transform = Arc<dyn Fn(&mut Document) -> Result<(), Error> + Send + Sync>;
type Names = BTreeMap<String, String>;
#[derive(Default, Clone)]
pub(crate) struct Migration {
    pub models: Names,
    pub fields: BTreeMap<String, Names>,
    pub rows: BTreeMap<String, Vec<Transform>>,
}

/// Changes from a named predecessor.
pub struct Version {
    previous: DbSchema,
    n: u32,
    added: Vec<Model>,
    migration: Migration,
    duplicate: bool,
    removed: Vec<String>,
    edits: BTreeMap<String, ModelChanges>,
}
#[derive(Default)]
/// Edits to one model after all renames.
pub struct ModelChanges {
    fields: BTreeMap<String, Field>,
    indexes: BTreeMap<String, bool>,
    optional: BTreeMap<String, bool>,
    duplicate: bool,
}
enum Field {
    Add(Type, Option<String>, bool),
    Replace(Type, Option<String>),
    Drop,
}

impl ModelChanges {
    fn field(mut self, key: &str, op: Field) -> Self {
        self.duplicate |= self.fields.insert(key.into(), op).is_some();
        self
    }
    fn toggle(mut self, key: &str, add: bool) -> Self {
        self.duplicate |= self.indexes.insert(key.into(), add).is_some();
        self
    }
    /// Add an index on a text, decimal or date field.
    pub fn index(self, key: &str) -> Self {
        self.toggle(key, true)
    }
    /// Remove an existing index.
    pub fn drop_index(self, key: &str) -> Self {
        self.toggle(key, false)
    }
    /// Add a required field with a new name.
    pub fn required(self, key: &str, t: Type) -> Self {
        self.field(key, Field::Add(t, None, false))
    }
    /// Add a field whose value may be `null`.
    pub fn optional(self, key: &str, t: Type) -> Self {
        self.field(key, Field::Add(t, None, true))
    }
    /// Add a new field that refers to a collection.
    pub fn required_reference(self, key: &str, target: &str) -> Self {
        self.field(key, Field::Add(Type::Text, Some(target.into()), false))
    }
    /// Add a reference whose value may be `null`.
    pub fn optional_reference(self, key: &str, target: &str) -> Self {
        self.field(key, Field::Add(Type::Text, Some(target.into()), true))
    }
    /// Replace an existing non-key field type and remove any reference.
    pub fn change_type(self, key: &str, t: Type) -> Self {
        self.field(key, Field::Replace(t, None))
    }
    /// Make an existing non-key field refer to the target collection.
    pub fn change_reference(self, key: &str, target: &str) -> Self {
        self.field(key, Field::Replace(Type::Text, Some(target.into())))
    }
    /// Remove a non-key field and its index after callbacks.
    pub fn drop_field(self, key: &str) -> Self {
        self.field(key, Field::Drop)
    }
    fn set_optional(mut self, key: &str, optional: bool) -> Self {
        self.duplicate |= self.optional.insert(key.into(), optional).is_some();
        self
    }
    /// Make an existing non-key field accept `null`.
    pub fn make_optional(self, key: &str) -> Self {
        self.set_optional(key, true)
    }
    /// Require an existing optional field to hold a value after `change_rows`.
    pub fn make_required(self, key: &str) -> Self {
        self.set_optional(key, false)
    }
    fn apply(self, m: &mut Definition) -> Result<(), Error> {
        if self.duplicate {
            return Err(Schema);
        }
        let Kind::Object(fields) = &mut m.root.kind else {
            unreachable!()
        };
        for (key, optional) in self.optional {
            if key == m.id || matches!(self.fields.get(&key), Some(Field::Add(..) | Field::Drop)) {
                return Err(Schema);
            }
            let field = fields.get_mut(&key).ok_or(Schema)?;
            if field.optional == optional {
                return Err(Schema);
            }
            field.optional = optional;
        }
        for (key, add) in self.indexes {
            if m.indexes.contains(&key) == add
                || (add && matches!(self.fields.get(&key), Some(Field::Drop)))
            {
                return Err(Schema);
            }
            if add {
                m.indexes.insert(name(&key)?);
            } else {
                m.indexes.remove(&key);
            }
        }
        for (key, op) in self.fields {
            if key == m.id || fields.contains_key(&key) == matches!(op, Field::Add(..)) {
                return Err(Schema);
            }
            let was_optional = fields.get(&key).is_some_and(|field| field.optional);
            m.references.remove(&key);
            match op {
                Field::Drop => {
                    fields.remove(&key);
                    m.indexes.remove(&key);
                }
                change => {
                    let (t, target, optional) = match change {
                        Field::Add(t, target, optional) => (t, target, optional),
                        Field::Replace(t, target) => (t, target, was_optional),
                        Field::Drop => unreachable!(),
                    };
                    if let Some(target) = target {
                        check_collection(&target)?;
                        m.references.insert(key.clone(), target);
                    }
                    let mut shape = t.0?;
                    shape.optional = optional;
                    fields.insert(name(&key)?, shape);
                }
            }
        }
        if m.indexes.len() > 16 {
            return Err(LimitExceeded);
        }
        let mut root = Shape::new(Kind::Object(BTreeMap::new()));
        for (k, f) in std::mem::take(fields) {
            let optional = f.optional;
            root.insert(&k, Type(Ok(f)), optional)?
        }
        m.root = root;
        Ok(())
    }
}

impl Version {
    /// Add a new empty collection.
    pub fn add_model(mut self, m: Model) -> Self {
        self.added.push(m);
        self
    }
    /// Rename a collection and redirect its references.
    pub fn rename_model(mut self, old: &str, new: &str) -> Self {
        self.duplicate |= self
            .migration
            .models
            .insert(old.into(), new.into())
            .is_some();
        self
    }
    /// Rename a top-level field and its index using the new collection name.
    pub fn rename_field(mut self, c: &str, old: &str, new: &str) -> Self {
        self.duplicate |= self
            .migration
            .fields
            .entry(c.into())
            .or_default()
            .insert(old.into(), new.into())
            .is_some();
        self
    }
    /// Convert known values and reject the rest. Preserve the ID and change only
    /// the row. Open can still fail after this function returns. Keep every
    /// released schema version and callback behavior in the application.
    /// A callback is required when an optional field becomes required, when
    /// an existing field changes type, or when a reference target changes.
    /// Adding a required reference also requires a callback; an optional
    /// reference starts at `null` without one. A new required date prevents
    /// a default only along required object fields. Optional objects start at
    /// `null`, and lists start empty.
    pub fn change_rows(
        mut self,
        c: &str,
        f: impl Fn(&mut Document) -> Result<(), Error> + Send + Sync + 'static,
    ) -> Self {
        self.migration
            .rows
            .entry(c.into())
            .or_default()
            .push(Arc::new(f));
        self
    }
}
impl Version {
    /// Remove an existing collection and its rows.
    pub fn drop_model(mut self, c: &str) -> Self {
        self.removed.push(c.into());
        self
    }
    /// Edit the model using its new names.
    pub fn change_model(mut self, c: &str, f: impl FnOnce(ModelChanges) -> ModelChanges) -> Self {
        let edits = self.edits.remove(c).unwrap_or_default();
        self.edits.insert(c.into(), f(edits));
        self
    }
}

/// A shared starting point for the next version.
pub struct Predecessor(DbSchema);
impl DbSchema {
    /// Continue the exact history of a released schema.
    pub fn from(previous: &Self) -> Predecessor {
        Predecessor(previous.clone())
    }
}
impl Predecessor {
    /// Declare only changes. Use new names after renaming.
    ///
    /// ```
    /// use json_vault::{DbSchema, Model, Type};
    /// let v1=DbSchema::new(1).add_model(Model::closed("books")
    ///     .primary_key("id",Type::Text)).build().unwrap();
    /// let v2=DbSchema::from(&v1).version(2)
    ///     .change_model("books",|m|m.required("read",Type::Boolean)).build().unwrap();
    /// ```
    pub fn version(self, n: u32) -> Version {
        Version {
            previous: self.0,
            n,
            added: vec![],
            migration: Migration::default(),
            duplicate: false,
            removed: vec![],
            edits: BTreeMap::new(),
        }
    }
}
impl Version {
    /// Validate all changes and keep the predecessor for opening older vaults.
    pub fn build(self) -> Result<DbSchema, Error> {
        let Self {
            previous,
            n,
            added,
            migration,
            duplicate,
            removed,
            edits,
        } = self;
        if n <= previous.version || duplicate {
            return Err(Schema);
        }
        // Compare complete models in the new namespace, including implicit links.
        let mut aligned = (*previous.models).clone();
        for (old, new) in &migration.models {
            check_collection(new)?;
            let mut model = aligned.remove(old).ok_or(Schema)?;
            model.collection = new.clone();
            if previous.models.contains_key(new) || aligned.insert(new.clone(), model).is_some() {
                return Err(Schema);
            }
        }
        for model in aligned.values_mut() {
            for target in model.references.values_mut() {
                if let Some(new) = migration.models.get(target) {
                    target.clone_from(new)
                }
            }
        }
        for (c, renames) in &migration.fields {
            let m = aligned.get_mut(c).ok_or(Schema)?;
            let Kind::Object(fields) = &mut m.root.kind else {
                unreachable!()
            };
            for (old, new) in renames {
                if renames.contains_key(new) || fields.contains_key(new) {
                    return Err(Schema);
                }
                let field = fields.remove(old).ok_or(Schema)?;
                fields.insert(name(new)?, field);
                if m.id == *old {
                    m.id.clone_from(new)
                }
                if m.indexes.remove(old) {
                    m.indexes.insert(new.clone());
                }
                if let Some(target) = m.references.remove(old) {
                    m.references.insert(new.clone(), target);
                }
            }
        }
        let mut next = DbSchema::new(n);
        for m in added {
            let model = m.0?;
            if migration.models.contains_key(&model.collection)
                || aligned.contains_key(&model.collection)
            {
                return Err(Schema);
            }
            next = next.add_model(Model(Ok(model)));
        }
        let mut kept = aligned.clone();
        for c in removed {
            kept.remove(&c).ok_or(Schema)?;
        }
        for (c, changes) in edits {
            changes.apply(kept.get_mut(&c).ok_or(Schema)?)?;
        }
        for m in kept.into_values() {
            next = next.add_model(Model(Ok(m)))
        }
        let next = next.finish(Some((previous, migration)))?;
        let migration = &next.previous.as_ref().unwrap().1;
        for c in migration
            .rows
            .keys()
            .chain(migration.fields.keys())
            .chain(migration.models.values())
        {
            if !aligned.contains_key(c) || !next.models.contains_key(c) {
                return Err(Schema);
            }
        }
        for (c, old) in aligned {
            let Some(new) = next.models.get(&c) else {
                continue;
            };
            if new.id != old.id {
                return Err(Schema);
            }
            let before = old.fields();
            for (k, t) in new.fields() {
                if let Some(names) = migration.fields.get(&c)
                    && names.contains_key(k)
                {
                    return Err(Schema);
                }
                let changed = match before.get(k) {
                    Some(previous) => {
                        old.references.get(k) != new.references.get(k)
                            || previous.kind != t.kind
                            || (previous.optional && !t.optional)
                    }
                    None => t.empty().is_none() || (new.references.contains_key(k) && !t.optional),
                };
                if changed && !migration.rows.contains_key(&c) {
                    return Err(Schema);
                }
            }
            if migration
                .fields
                .get(&c)
                .is_some_and(|names| names.values().any(|to| !new.fields().contains_key(to)))
            {
                return Err(Schema);
            }
        }
        Ok(next)
    }
}

impl Definition {
    pub(crate) fn fields(&self) -> &BTreeMap<String, Shape> {
        let Kind::Object(fields) = &self.root.kind else {
            unreachable!()
        };
        fields
    }
}
impl Shape {
    pub(crate) fn empty(&self) -> Option<Document> {
        if self.optional {
            return Some(Document::Null);
        }
        Some(match &self.kind {
            Kind::Date => return None,
            Kind::Text => "".into(),
            Kind::Decimal => "0".into(),
            Kind::Integer => 0.into(),
            Kind::Boolean => false.into(),
            Kind::Array(_) => Document::Array(vec![]),
            Kind::Object(fields) => Document::Object(
                fields
                    .iter()
                    .map(|(k, f)| Some((k.clone(), f.empty()?)))
                    .collect::<Option<_>>()?,
            ),
        })
    }
}
