use super::*;
use crate::{Document, Error, schema::Migration, validation::discard};

pub(super) struct Load {
    state: State,
    steps: Vec<(Migration, DbSchema)>,
    last: String,
    count: usize,
}

impl Load {
    pub fn new(mut schema: DbSchema, limits: Limits, stored: u32, binding: &str) -> Result<Self> {
        require(stored != 0)?;
        if stored > schema.version {
            return Err(NewerVault);
        }
        let mut steps = Vec::new();

        while schema.version > stored {
            let (previous, step) =
                std::sync::Arc::unwrap_or_clone(schema.previous.take().ok_or(OlderVault)?);
            steps.push((step, schema));
            schema = previous;
        }
        if schema.version != stored {
            return Err(OlderVault);
        }
        let state = State::start(schema, limits, 0)?;
        if serialization::binding(&state) != binding {
            return Err(Schema(Error::Schema));
        }
        Ok(Self {
            state,
            steps,
            last: String::new(),
            count: 0,
        })
    }
    pub fn collection(&mut self, name: &str) -> Result<()> {
        require(self.last.as_str() < name && self.state.tables.contains_key(name))?;
        self.last = name.into();
        self.count += 1;
        Ok(())
    }
    pub fn row(
        &mut self,
        name: &str,
        bytes: &[u8],
        part: u8,
        expected: Option<&str>,
        prior: &mut String,
    ) -> Result<()> {
        bounded(bytes.len(), MIB)?;
        let mut doc = serialization::canonical(bytes, false).map_err(|e| {
            if e == serialization::parse::Fault::Limit {
                VaultError::Limits
            } else {
                Damaged
            }
        })?;
        let key = &self.state.tables[name].model.id;
        let id = doc
            .get(key)
            .and_then(Document::as_str)
            .ok_or(Schema(Error::Document))?;
        require(bucket(id) == part && id > prior.as_str() && expected.is_none_or(|x| x == id))?;
        prior.clear();
        prior.push_str(id);
        self.state.insert(name, &mut doc)?;
        Ok(())
    }
    pub fn finish(mut self) -> Result<Database> {
        require(self.count == self.state.tables.len())?;
        while let Some((step, schema)) = self.steps.pop() {
            self.state.link()?;
            self.state = upgrade(self.state, step, schema)?;
        }
        Ok(Database::finish(self.state)?)
    }
}

fn upgrade(old: State, mut step: Migration, schema: DbSchema) -> Result<State> {
    let mut next = State::start(schema, old.limits, 0)?;
    for (source, table) in old.tables {
        let name = step.models.get(&source).unwrap_or(&source);
        let Some(target) = next.tables.get(name) else {
            continue;
        };
        let model = target.model.clone();
        let renames = step.fields.get(name);
        let callbacks = step.rows.remove(name).unwrap_or_default();
        let mut prior = table
            .model
            .fields()
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        for (from, to) in renames.into_iter().flatten() {
            prior.remove(from);
            prior.insert(to.clone());
        }
        let defaults: Vec<_> = model
            .fields()
            .iter()
            .filter(|(k, _)| !prior.contains(*k) && !model.references.contains_key(*k))
            .filter_map(|(k, t)| Some((k.clone(), t.empty()?)))
            .collect();
        prior.retain(|k| !model.fields().contains_key(k));
        for (id, row) in table.rows.iter() {
            let mut value = Temporary(row.document.clone());
            let fields = value.0.as_object_mut().unwrap();
            for (from, to) in renames.into_iter().flatten() {
                let v = fields.remove(from).unwrap();
                fields.insert(to.clone(), v);
            }
            fields.extend(defaults.iter().cloned());
            for callback in &callbacks {
                callback(&mut value.0).map_err(Schema)?;
            }
            let fields = value.0.as_object_mut().ok_or(Schema(Error::Document))?;
            for k in &prior {
                if let Some(v) = fields.remove(k) {
                    discard(v)
                }
            }
            if next.insert(name, &mut value.0)? != *id {
                return Err(Schema(Error::Document));
            }
        }
    }
    Ok(next)
}

// A callback may replace a document with an arbitrarily deep value.
struct Temporary(Document);
impl Drop for Temporary {
    fn drop(&mut self) {
        discard(self.0.take())
    }
}
