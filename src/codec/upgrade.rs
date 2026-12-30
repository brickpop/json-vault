use super::*;
use crate::{Document, Error, schema::Migration};

pub(crate) struct Load {
    pub(super) state: State,
    steps: Vec<(Migration, DbSchema)>,
}

impl Load {
    pub fn new(mut schema: DbSchema, limits: Limits, stored: u32, binding: &str) -> Result<Self> {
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
        if state.binding != binding {
            return Err(Schema(Error::Schema));
        }
        Ok(Self { state, steps })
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
        let mut doc = serialization::canonical(bytes).map_err(|_| Damaged)?;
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
    // A merge base is only compared. Each row still passes type and budget
    // checks at every version, but cross-row rules apply to the two tips.
    #[cfg(feature = "remote")]
    pub fn comparison(mut self) -> Result<crate::Snapshot> {
        while let Some((step, schema)) = self.steps.pop() {
            self.state = upgrade(self.state, step, schema)?;
        }
        Ok(std::sync::Arc::new(self.state))
    }
    pub fn finish(mut self) -> Result<Database> {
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
            .filter(|(k, _)| !prior.contains(*k))
            .filter_map(|(k, t)| Some((k.clone(), t.empty()?)))
            .collect();
        prior.retain(|k| !model.fields().contains_key(k));
        for (id, row) in table.rows.iter() {
            let mut value = row.document.clone();
            let fields = value.as_object_mut().unwrap();
            for (from, to) in renames.into_iter().flatten() {
                let v = fields.remove(from).unwrap();
                fields.insert(to.clone(), v);
            }
            fields.extend(defaults.iter().cloned());
            for callback in &callbacks {
                callback(&mut value).map_err(Schema)?;
            }
            let fields = value.as_object_mut().ok_or(Schema(Error::Document))?;
            for k in &prior {
                fields.remove(k);
            }
            if next.insert(name, &mut value)? != *id {
                return Err(Schema(Error::Document));
            }
        }
    }
    Ok(next)
}
