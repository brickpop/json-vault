use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Fault {
    Syntax,
    Duplicate,
    Limit,
}
pub(crate) fn decode(bytes: &[u8], manifest: bool) -> Result<Value, Fault> {
    let mut parser = serde_json::Deserializer::from_slice(bytes);
    let mut budget = Budget {
        manifest,
        remaining: if manifest { 1 + 5 + 6 + 2048 } else { 65536 },
        fault: Fault::Syntax,
    };
    let value = Node {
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
            || (self.budget.manifest && self.index >= 2048)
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
    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        if self.budget.manifest {
            Ok(Value::Null)
        } else {
            Err(self.budget.reject(Fault::Syntax))
        }
    }
    fn visit_bool<E: Error>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }
    fn visit_u64<E: Error>(self, v: u64) -> Result<Value, E> {
        if v > i64::MAX as u64 {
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
            let max = if self.budget.manifest { 2048 } else { 256 };
            if fields.len() >= max || key.len() > 256 {
                return Err(self.budget.reject(Fault::Limit));
            }
            let v = input.next_value_seed(Node {
                index: 0,
                budget: self.budget,
                depth: self.depth + 1,
            })?;
            fields.insert(key, v);
        }
        Ok(Value::Object(fields))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
        let mut array = Vec::new();
        while let Some(value) = input.next_element_seed(Node {
            index: array.len(),
            budget: self.budget,
            depth: self.depth + 1,
        })? {
            array.push(value);
        }
        Ok(Value::Array(array))
    }
}

#[test]
fn parser_limits() {
    for (manifest, max) in [(true, 4), (false, 8)] {
        for depth in [max, max + 1] {
            let nested = format!("{}1{}", "[".repeat(depth - 1), "]".repeat(depth - 1));
            assert_eq!(decode(nested.as_bytes(), manifest).is_ok(), depth == max);
        }
    }
    for n in [65535, 65536] {
        let input = super::encode(serde_json::json!(vec![1; n]));
        assert_eq!(decode(&input, false).is_ok(), n == 65535);
    }
    for n in [2048, 2049] {
        let fields = (0..n)
            .map(|i| (format!("c{i}"), Value::Bool(true)))
            .collect();
        assert_eq!(
            decode(&super::encode(Value::Object(fields)), true).is_ok(),
            n == 2048
        );
    }
    assert_eq!(decode(br#"{"id":1,"id":["#, false), Err(Fault::Duplicate));
}
