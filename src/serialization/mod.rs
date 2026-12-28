//! Canonical JSON documents and trusted schema identity shared by both profiles.
use crate::{
    State,
    schema::{Kind, Shape},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
pub(crate) mod parse;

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
    match &s.kind {
        Kind::Text => json!("text"),
        Kind::Integer => json!("integer"),
        Kind::Boolean => json!("boolean"),
        Kind::Date => json!("date"),
        Kind::Decimal => json!("decimal"),
        Kind::Array(inner) => Value::Array(vec![shape(inner)]),
        Kind::Object(fields) => {
            Value::Object(fields.iter().map(|(k, v)| (k.clone(), shape(v))).collect())
        }
    }
}
pub(crate) fn binding(state: &State) -> String {
    fingerprint(
        state.version,
        state
            .tables
            .iter()
            .map(|(name, table)| (name, table.model.as_ref())),
    )
}

pub(crate) fn fingerprint<'a>(
    version: u32,
    models: impl Iterator<Item = (&'a String, &'a crate::Definition)>,
) -> String {
    let models: Vec<_> = models
        .map(|(name, m)| json!([name, m.id, shape(&m.root), m.references, m.indexes]))
        .collect();
    hex(Sha256::digest(encode(json!([version, models]))))
}

pub(crate) fn canonical(bytes: &[u8], shape: Option<&Shape>) -> Result<Value, parse::Fault> {
    let mut value = parse::decode(bytes, shape.is_none(), shape)?;
    value.sort_all_objects();
    let encoded = serde_json::to_vec(&value).map_err(|_| parse::Fault::Syntax)?;
    #[cfg(feature = "client-codec")]
    let encoded = zeroize::Zeroizing::new(encoded);
    if encoded.as_slice() != bytes {
        return Err(parse::Fault::Syntax);
    }
    Ok(value)
}
