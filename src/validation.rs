use crate::{
    Definition, Document, Error, check_id,
    schema::{Kind, Shape},
};
use Error::{Document as Invalid, LimitExceeded};
use std::io::{self, Write};

pub(super) const MIB: usize = 1 << 20;
pub(super) const DATABASE_BYTES: usize = 256 * MIB;
fn date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b
            .iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return false;
    }
    let number = |start: usize, end: usize| s[start..end].parse::<u32>().unwrap();
    let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
    if year == 0 || !(1..=12).contains(&month) {
        return false;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    day >= 1 && day <= days[month as usize - 1]
}
fn decimal(s: &str) -> bool {
    let negative = s.starts_with('-');
    let digits = s.strip_prefix('-').unwrap_or(s);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    !whole.is_empty()
        && (whole == "0" || !whole.starts_with('0'))
        && whole.bytes().all(|b| b.is_ascii_digit())
        && !fraction.is_empty()
        && fraction.bytes().all(|b| b.is_ascii_digit())
        && (!negative || whole.bytes().any(|b| b != b'0') || fraction.bytes().any(|b| b != b'0'))
}
#[derive(Clone, Copy, Default)]
pub(super) struct Budget {
    pub rows: usize,
    values: usize,
    pub encoded: usize,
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
        charge(&mut self.values, cost.values, 20_000_000)?;
        charge(&mut self.encoded, cost.encoded, DATABASE_BYTES)?;
        Ok(())
    }

    pub fn remove(&mut self, cost: Self) {
        self.rows -= cost.rows;
        self.values -= cost.values;
        self.encoded -= cost.encoded;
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
        self.visit(&model.root, row, &mut 0)?;
        let mut bytes = Size::default();
        serde_json::to_writer(&mut bytes, row).map_err(|_| LimitExceeded)?;
        charge(&mut self.encoded, bytes.0, DATABASE_BYTES)?;
        let id = row[&model.id].as_str().ok_or(Invalid)?;
        check_id(id)?;
        for field in model.references.keys() {
            check_id(row[field].as_str().ok_or(Invalid)?)?;
        }
        Ok(id)
    }
    // A checked schema bounds recursion, even for an over-deep input.
    fn visit(&mut self, shape: &Shape, value: &Document, count: &mut usize) -> Result<(), Error> {
        charge(count, 1, 65536)?;
        charge(&mut self.values, 1, 20_000_000)?;
        match (&shape.kind, value) {
            (Kind::Integer, Document::Number(n)) if n.is_i64() => (),
            (Kind::Boolean, Document::Bool(_)) => (),
            (Kind::Text, Document::String(_)) => (),
            (Kind::Date, Document::String(s)) if date(s) => (),
            (Kind::Decimal, Document::String(s)) if decimal(s) => (),
            (Kind::Array(item), Document::Array(items)) => {
                for v in items {
                    self.visit(item, v, count)?;
                }
            }
            (Kind::Object(fields), Document::Object(obj)) if fields.len() == obj.len() => {
                for (key, field) in fields {
                    self.visit(field, obj.get(key).ok_or(Invalid)?, count)?;
                }
            }
            _ => return Err(Invalid),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DbSchema, Model, Type};
    use serde_json::json;

    #[test]
    fn charge_rows_values_and_encoded_bytes() {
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
            values: 20_000_000 - 3,
            encoded: DATABASE_BYTES - row.to_string().len(),
        };
        assert!(b.validate(model, &row, 1).is_ok());
        assert_eq!((b.values, b.encoded), (20_000_000, DATABASE_BYTES));
        for mut b in [
            Budget {
                values: b.values - 2,
                ..Default::default()
            },
            Budget {
                encoded: b.encoded - row.to_string().len() + 1,
                ..Default::default()
            },
        ] {
            assert!(matches!(b.validate(model, &row, 1), Err(LimitExceeded)));
        }
    }
}
