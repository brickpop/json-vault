//! Canonical JSON documents and trusted schema identity shared by both profiles.
use crate::schema::{Kind, Shape};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(crate) fn encode(mut value: Value) -> Vec<u8> {
    value.sort_all_objects();
    serde_json::to_vec(&value).expect("bounded JSON value")
}
pub(crate) fn hex(digest: impl AsRef<[u8]>) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(64);
    for byte in digest.as_ref() {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}
fn shape(s: &Shape) -> Value {
    let value = match &s.kind {
        Kind::Text => json!("text"),
        Kind::Integer => json!("integer"),
        Kind::Boolean => json!("boolean"),
        Kind::Date => json!("date"),
        Kind::Decimal => json!("decimal"),
        Kind::Array(inner) => Value::Array(vec![shape(inner)]),
        Kind::Object(fields) => {
            Value::Object(fields.iter().map(|(k, v)| (k.clone(), shape(v))).collect())
        }
    };
    if s.optional {
        json!(["optional", value])
    } else {
        value
    }
}
pub(crate) fn fingerprint(schema: &crate::DbSchema) -> String {
    let models: Vec<_> = schema
        .models
        .iter()
        .map(|(name, m)| json!([name, m.id, shape(&m.root), m.references, m.indexes]))
        .collect();
    let (steps, parent) = match schema.previous.as_deref() {
        None => (json!([[], [], []]), None),
        Some((prior, step)) => {
            let models: Vec<_> = step.models.iter().collect();
            let fields: Vec<_> = step
                .fields
                .iter()
                .flat_map(|(c, map)| map.iter().map(move |(from, to)| (c, from, to)))
                .collect();
            let rows: Vec<_> = step.rows.keys().collect();
            (json!([models, fields, rows]), Some(&prior.binding))
        }
    };
    hex(Sha256::digest(encode(json!([
        schema.version,
        models,
        steps,
        parent
    ]))))
}

pub(crate) fn canonical(bytes: &[u8]) -> Result<Value, ()> {
    let mut value: Value = serde_json::from_slice(bytes).map_err(|_| ())?;
    value.sort_all_objects();
    let encoded = serde_json::to_vec(&value).map_err(|_| ())?;
    let encoded = zeroize::Zeroizing::new(encoded);
    if encoded.as_slice() != bytes {
        return Err(());
    }
    Ok(value)
}
