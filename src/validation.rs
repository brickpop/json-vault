use crate::{
    Definition, Document, Error, check_id,
    schema::{Kind, Shape},
};
use Error::{Document as Invalid, LimitExceeded};
use std::io::{self, Write};

pub(super) const MIB: usize = 1 << 20;
#[derive(Clone, Copy, Default)]
pub(super) struct Budget {
    pub rows: usize,
    values: usize,
    strings: usize,
    pub encoded: usize,
    entries: usize,
    material: usize,
}
pub(super) fn charge(total: &mut usize, n: usize, limit: usize) -> Result<(), Error> {
    *total = total
        .checked_add(n)
        .filter(|v| *v <= limit)
        .ok_or(LimitExceeded)?;
    Ok(())
}

// Count compact UTF-8 bytes including syntax and escapes without allocating a row buffer.
#[derive(Default)]
struct Size(usize);
impl Write for Size {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        charge(&mut self.0, buf.len(), MIB).map_err(|_| io::ErrorKind::FileTooLarge)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Budget {
    pub fn add(&mut self, cost: Self, max_rows: usize) -> Result<(), Error> {
        charge(&mut self.rows, cost.rows, max_rows)?;
        charge(&mut self.values, cost.values, 2_000_000)?;
        charge(&mut self.strings, cost.strings, 64 * MIB)?;
        charge(&mut self.encoded, cost.encoded, 64 * MIB)?;
        charge(&mut self.entries, cost.entries, 1_000_000)?;
        charge(&mut self.material, cost.material, 64 * MIB)
    }

    pub fn remove(&mut self, cost: Self) {
        self.rows -= cost.rows;
        self.values -= cost.values;
        self.strings -= cost.strings;
        self.encoded -= cost.encoded;
        self.entries -= cost.entries;
        self.material -= cost.material;
    }

    pub fn validate<'a>(
        &mut self,
        model: &Definition,
        row: &'a Document,
        max_rows: usize,
    ) -> Result<(&'a str, Self), Error> {
        let mut cost = Self::default();
        let id = cost.measure(model, row)?;
        self.add(cost, max_rows)?;
        Ok((id, cost))
    }

    pub fn measure<'a>(&mut self, model: &Definition, row: &'a Document) -> Result<&'a str, Error> {
        self.rows = 1;
        #[cfg(test)]
        crate::edit::work(|w| w.validations += 1);
        self.visit(&model.root, row, &mut 0)?;
        let mut bytes = Size::default();
        serde_json::to_writer(&mut bytes, row).map_err(|_| LimitExceeded)?;
        charge(&mut self.encoded, bytes.0, 64 * MIB)?;
        let id = row[&model.id].as_str().ok_or(Invalid)?;
        check_id(id)?;
        for field in model.references.keys() {
            check_id(row[field].as_str().ok_or(Invalid)?)?;
        }
        // Charge every index entry before building buckets.
        for field in &model.indexes {
            charge(&mut self.entries, 1, 1_000_000)?;
            let component = row[field].as_str().ok_or(Invalid)?;
            charge(&mut self.material, id.len() + component.len() + 4, 64 * MIB)?;
        }
        Ok(id)
    }
    // A checked schema bounds recursion, even for an over-deep input.
    fn visit(&mut self, shape: &Shape, value: &Document, count: &mut usize) -> Result<(), Error> {
        charge(count, 1, 65536)?;
        charge(&mut self.values, 1, 2_000_000)?;
        match (&shape.kind, value) {
            (Kind::Integer, Document::Number(n)) if n.is_i64() => (),
            (Kind::Text, Document::String(s)) => charge(&mut self.strings, s.len(), 64 * MIB)?,
            (Kind::Array(item), Document::Array(items)) => {
                for v in items {
                    self.visit(item, v, count)?;
                }
            }
            (Kind::Object(fields), Document::Object(obj)) if fields.len() == obj.len() => {
                for (key, field) in fields {
                    charge(&mut self.strings, key.len(), 64 * MIB)?;
                    self.visit(field, obj.get(key).ok_or(Invalid)?, count)?;
                }
            }
            _ => return Err(Invalid),
        }
        Ok(())
    }
}

// Rejected values may have arbitrary depth. Avoid recursive Value destruction.
pub(super) fn discard(value: Document) {
    enum Children {
        Array(std::vec::IntoIter<Document>),
        Object(serde_json::map::IntoIter),
    }
    let mut stack = Vec::new();
    let mut current = value;
    loop {
        match current {
            Document::Array(a) => stack.push(Children::Array(a.into_iter())),
            Document::Object(o) => stack.push(Children::Object(o.into_iter())),
            _ => (),
        }
        loop {
            let child = match stack.last_mut() {
                Some(Children::Array(a)) => a.next(),
                Some(Children::Object(o)) => o.next().map(|(_, value)| value),
                None => return,
            };
            if let Some(value) = child {
                current = value;
                break;
            }
            stack.pop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DbSchema, Model, Type};
    use serde_json::json;

    #[test]
    fn charge_each_candidate_budget_before_inserting() {
        let schema = DbSchema::new(1)
            .add_model(
                Model::closed("m")
                    .primary_key("id", Type::Text)
                    .required("v", Type::Text)
                    .index("v")
                    .index("id"),
            )
            .build()
            .unwrap();
        let model = &schema.models["m"];
        let row = json!({"id":"ab","v":"\n"});
        let mut b = Budget {
            rows: 0,
            values: 2_000_000 - 3,
            strings: 64 * MIB - 6,
            encoded: 64 * MIB - row.to_string().len(),
            entries: 999_998,
            material: 64 * MIB - 15,
        };
        assert!(b.validate(model, &row, 1).is_ok());
        assert_eq!(
            (b.values, b.strings, b.encoded, b.entries, b.material),
            (2_000_000, 64 * MIB, 64 * MIB, 1_000_000, 64 * MIB)
        );
        for mut b in [
            Budget {
                values: b.values - 2,
                ..Default::default()
            },
            Budget {
                strings: b.strings - 5,
                ..Default::default()
            },
            Budget {
                encoded: b.encoded - row.to_string().len() + 1,
                ..Default::default()
            },
            Budget {
                entries: b.entries - 1,
                ..Default::default()
            },
            Budget {
                material: b.material - 14,
                ..Default::default()
            },
        ] {
            assert!(matches!(b.validate(model, &row, 1), Err(LimitExceeded)));
        }
    }
}
