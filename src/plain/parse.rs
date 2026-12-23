use super::{Kind, Shape, SnapshotError};
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Fault {
    Syntax,
    Duplicate,
    Field,
    Limit,
}
impl From<Fault> for SnapshotError {
    fn from(f: Fault) -> Self {
        if f == Fault::Field {
            Self::Validation(crate::Error::Document)
        } else if f == Fault::Limit {
            Self::LimitExceeded
        } else {
            Self::Malformed
        }
    }
}

pub(super) fn decode(bytes: &[u8], manifest: bool, shape: Option<&Shape>) -> Result<Value, Fault> {
    let mut parser = serde_json::Deserializer::from_slice(bytes);
    let mut budget = Budget {
        manifest,
        remaining: if manifest { 1 + 5 + 256 * 5 } else { 65536 },
        fault: Fault::Syntax,
    };
    let value = Node {
        shape,
        index: 0,
        budget: &mut budget,
        depth: 1,
    }
    .deserialize(&mut parser)
    .map_err(|_| budget.fault)?;
    parser.end().map_err(|_| Fault::Syntax)?;
    Ok(value)
}
struct Budget {
    manifest: bool,
    remaining: usize,
    fault: Fault,
}
struct Node<'a> {
    shape: Option<&'a Shape>,
    budget: &'a mut Budget,
    depth: usize,
    index: usize,
}
impl Budget {
    fn reject<E: Error>(&mut self, f: Fault) -> E {
        self.fault = f;
        E::custom("invalid snapshot")
    }
}
impl<'de> DeserializeSeed<'de> for Node<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        let max_depth = if self.budget.manifest { 4 } else { 8 };
        if self.depth > max_depth
            || self.budget.remaining == 0
            || (self.budget.manifest && self.index >= 256)
        {
            return Err(self.budget.reject(Fault::Limit));
        }
        self.budget.remaining -= 1;
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Node<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("bounded JSON")
    }
    fn visit_str<E: Error>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.into()))
    }
    fn visit_i64<E: Error>(self, v: i64) -> Result<Value, E> {
        Ok(Value::from(v))
    }
    fn visit_u64<E: Error>(self, v: u64) -> Result<Value, E> {
        if !self.budget.manifest && v > i64::MAX as u64 {
            return Err(self.budget.reject(Fault::Syntax));
        }
        Ok(Value::from(v))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = input.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(self.budget.reject(Fault::Duplicate));
            }
            if fields.len() >= 256 || key.len() > 256 {
                return Err(self.budget.reject(Fault::Limit));
            }
            let shape = match self.shape.map(|s| &s.kind) {
                Some(Kind::Object(schema)) => match schema.get(&key) {
                    Some(child) => Some(child),
                    None => return Err(self.budget.reject(Fault::Field)),
                },
                Some(_) => return Err(self.budget.reject(Fault::Field)),
                None => None,
            };
            let v = input.next_value_seed(Node {
                shape,
                index: 0,
                budget: self.budget,
                depth: self.depth + 1,
            })?;
            fields.insert(key, v);
        }
        Ok(Value::Object(fields))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
        let shape = match self.shape.map(|s| &s.kind) {
            Some(Kind::Array(child)) => Some(child.as_ref()),
            Some(_) => return Err(self.budget.reject(Fault::Field)),
            None => None,
        };
        let mut array = Vec::new();
        while let Some(value) = input.next_element_seed(Node {
            shape,
            index: array.len(),
            budget: self.budget,
            depth: self.depth + 1,
        })? {
            array.push(value);
        }
        Ok(Value::Array(array))
    }
}
