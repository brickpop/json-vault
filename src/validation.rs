use crate::{
    Definition, Document, Error, check_id,
    schema::{Kind, Shape},
};
use Error::{Document as Invalid, LimitExceeded};
use std::io::{self, Write};

pub(super) const MIB: usize = 1 << 20;
pub(super) const DATABASE_BYTES: usize = 256 * MIB;
pub(super) const MEMORY_CEILING: usize = 1_500_000_000;
// Cross-platform admission costs for one published snapshot, calibrated on
// Linux ARM64. After v0.1 these costs may only go down, so an existing vault
// accepted on one platform remains acceptable on every platform.
const ROW_MEMORY: usize = 180;
const REFERENCE_MEMORY: usize = 80;
const SMALL_OBJECT_MEMORY: usize = 680;
const LARGE_OBJECT_BASE: usize = 750;
const LARGE_OBJECT_FIELD: usize = 110;
const LIST_SLOT_MEMORY: usize = 40;
pub(super) const INDEX_ENTRY_MEMORY: usize = 40;
const INDEX_BUCKET_MEMORY: usize = 310;
fn allocation(bytes: usize) -> usize {
    if bytes == 0 {
        0
    } else {
        ((bytes + 23) & !15).max(32)
    }
}
pub(super) fn index_value_cost(value: &str) -> usize {
    INDEX_BUCKET_MEMORY + allocation(16 + value.len())
}
pub(super) fn index_key_cost(value: Option<&str>) -> usize {
    value.map_or(INDEX_BUCKET_MEMORY + allocation(16), index_value_cost)
}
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
    pub estimated_memory: usize,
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
    pub fn add(&mut self, cost: Self, max_rows: usize, max_memory: usize) -> Result<(), Error> {
        charge(&mut self.rows, cost.rows, max_rows)?;
        charge(&mut self.encoded, cost.encoded, DATABASE_BYTES)?;
        charge(
            &mut self.estimated_memory,
            cost.estimated_memory,
            max_memory,
        )?;
        Ok(())
    }

    pub fn add_memory(&mut self, bytes: usize) -> Result<(), Error> {
        charge(&mut self.estimated_memory, bytes, usize::MAX)
    }

    pub fn remove_memory(&mut self, bytes: usize) {
        self.estimated_memory -= bytes;
    }

    pub fn check_memory(&self, max_memory: usize) -> Result<(), Error> {
        if self.estimated_memory > max_memory {
            Err(LimitExceeded)
        } else {
            Ok(())
        }
    }

    pub fn remove(&mut self, cost: Self) {
        self.rows -= cost.rows;
        self.estimated_memory -= cost.estimated_memory;
        self.encoded -= cost.encoded;
    }

    pub fn validate<'a>(
        &mut self,
        model: &Definition,
        row: &'a Document,
        max_rows: usize,
        max_memory: usize,
    ) -> Result<(&'a str, Self), Error> {
        let mut cost = Self::default();
        let id = cost.measure(model, row)?;
        self.add(cost, max_rows, max_memory)?;
        Ok((id, cost))
    }

    pub fn measure<'a>(&mut self, model: &Definition, row: &'a Document) -> Result<&'a str, Error> {
        self.rows = 1;
        let id = row
            .get(&model.id)
            .and_then(Document::as_str)
            .ok_or(Invalid)?;
        self.add_memory(ROW_MEMORY + allocation(16 + id.len()))?;
        self.visit(&model.root, row, &mut 0)?;
        let mut bytes = Size::default();
        serde_json::to_writer(&mut bytes, row).map_err(|_| LimitExceeded)?;
        charge(&mut self.encoded, bytes.0, DATABASE_BYTES)?;
        check_id(id)?;
        self.check_memory(MEMORY_CEILING)?;
        Ok(id)
    }
    // A checked schema bounds recursion, even for an over-deep input.
    fn visit(&mut self, shape: &Shape, value: &Document, count: &mut usize) -> Result<(), Error> {
        charge(count, 1, 65536)?;
        if shape.optional && value.is_null() {
            return Ok(());
        }
        match value {
            Document::String(text) => self.add_memory(allocation(text.len()))?,
            Document::Array(items) if !items.is_empty() => {
                self.add_memory(allocation(
                    LIST_SLOT_MEMORY * items.len().next_power_of_two().max(4),
                ))?;
            }
            Document::Object(fields) => {
                let entries = if fields.len() <= 11 {
                    SMALL_OBJECT_MEMORY
                } else {
                    LARGE_OBJECT_BASE + LARGE_OBJECT_FIELD * fields.len()
                };
                self.add_memory(entries)?;
                for key in fields.keys() {
                    self.add_memory(allocation(key.len()))?;
                }
            }
            _ => {}
        }
        match (&shape.kind, value) {
            (Kind::Integer, Document::Number(n))
                if n.is_i64() && (n.as_i64() != Some(0) || n.to_string() != "-0") => {}
            (Kind::Boolean, Document::Bool(_)) => (),
            (Kind::Reference(_), Document::String(id)) => {
                check_id(id)?;
                self.add_memory(REFERENCE_MEMORY)?
            }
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
    fn memory_and_encoded_bytes_are_bounded() {
        assert_eq!(allocation(0), 0);
        let schema = DbSchema::new(1)
            .add_model(
                Model::closed("m")
                    .primary_key("id", Type::Text)
                    .required("v", Type::Text),
            )
            .build()
            .unwrap();
        let model = &schema.models["m"];
        let row = json!({"id":"ab","v":"\n"});
        let mut cost = Budget::default();
        cost.measure(model, &row).unwrap();
        assert_eq!(
            cost.estimated_memory,
            ROW_MEMORY
                + allocation(18)
                + SMALL_OBJECT_MEMORY
                + allocation(2) * 2
                + allocation(2)
                + allocation(1)
        );
        let mut budget = Budget::default();
        budget.add(cost, 1, cost.estimated_memory).unwrap();
        assert!(matches!(
            Budget::default().add(cost, 1, cost.estimated_memory - 1),
            Err(LimitExceeded)
        ));
        assert!(matches!(
            Budget {
                encoded: DATABASE_BYTES - cost.encoded + 1,
                ..Default::default()
            }
            .add(cost, 1, MEMORY_CEILING),
            Err(LimitExceeded)
        ));
    }

    #[test]
    fn index_cost_has_exact_load_and_edit_boundary() {
        use crate::{Database, Edit, Limits};
        let schema = DbSchema::new(1)
            .add_model(
                Model::closed("m")
                    .primary_key("id", Type::Text)
                    .required("group", Type::Text)
                    .index("group"),
            )
            .build()
            .unwrap();
        let row = json!({"id":"a","group":"x"});
        let mut cost = Budget::default();
        cost.measure(&schema.models["m"], &row).unwrap();
        let exact = cost.estimated_memory + INDEX_ENTRY_MEMORY + index_value_cost("x");
        let limits = Limits::default().max_memory_bytes(exact);
        assert!(
            Database::memory_with_limits(schema.clone(), vec![("m", row.clone())], limits).is_ok()
        );
        assert!(matches!(
            Database::memory_with_limits(
                schema.clone(),
                vec![("m", row.clone())],
                limits.max_memory_bytes(exact - 1)
            ),
            Err(LimitExceeded)
        ));
        let db = Database::memory_with_limits(schema.clone(), vec![], limits).unwrap();
        let first = db
            .apply(db.view().revision(), vec![Edit::put("m", row.clone())])
            .unwrap();
        assert!(matches!(
            db.apply(
                first.revision.clone(),
                vec![Edit::put("m", json!({"id":"b","group":"x"}))]
            ),
            Err(LimitExceeded)
        ));
        db.apply(first.revision, vec![Edit::delete("m", "a")])
            .unwrap();
        db.apply(
            db.view().revision(),
            vec![Edit::put("m", json!({"id":"b","group":"x"}))],
        )
        .unwrap();
        let smaller =
            Database::memory_with_limits(schema, vec![], limits.max_memory_bytes(exact - 1))
                .unwrap();
        assert!(matches!(
            smaller.apply(smaller.view().revision(), vec![Edit::put("m", row)]),
            Err(LimitExceeded)
        ));
    }

    #[test]
    fn null_and_empty_index_groups_have_exact_costs() {
        use crate::{Database, Edit, Limits};
        let schema = DbSchema::new(1)
            .add_model(
                Model::closed("items")
                    .primary_key("id", Type::Text)
                    .optional("group", Type::Text)
                    .index("group"),
            )
            .build()
            .unwrap();
        let rows = [
            json!({"id":"n1","group":null}),
            json!({"id":"n2","group":null}),
            json!({"id":"e1","group":""}),
        ];
        let measured = rows
            .iter()
            .map(|row| {
                let mut cost = Budget::default();
                cost.measure(&schema.models["items"], row).unwrap();
                cost.estimated_memory
            })
            .collect::<Vec<_>>();
        let exact = measured.iter().sum::<usize>()
            + 3 * INDEX_ENTRY_MEMORY
            + index_key_cost(None)
            + index_key_cost(Some(""));
        assert_eq!(index_key_cost(None), INDEX_BUCKET_MEMORY + allocation(16));
        let limits = Limits::default().max_memory_bytes(exact);
        let input = || rows.iter().cloned().map(|row| ("items", row)).collect();
        assert!(matches!(
            Database::memory_with_limits(
                schema.clone(),
                input(),
                limits.max_memory_bytes(exact - 1)
            ),
            Err(LimitExceeded)
        ));
        let empty = Database::memory_with_limits(schema.clone(), vec![], limits).unwrap();
        empty
            .apply(
                empty.view().revision(),
                rows.iter()
                    .cloned()
                    .map(|row| Edit::put("items", row))
                    .collect(),
            )
            .unwrap();
        assert_eq!(empty.0.snapshot().budget.estimated_memory, exact);
        let tight = Database::memory_with_limits(
            schema.clone(),
            vec![],
            limits.max_memory_bytes(exact - 1),
        )
        .unwrap();
        let prior = tight.view().revision();
        assert!(matches!(
            tight.apply(
                prior.clone(),
                rows.iter()
                    .cloned()
                    .map(|row| Edit::put("items", row))
                    .collect()
            ),
            Err(LimitExceeded)
        ));
        assert_eq!(tight.view().revision(), prior);
        let db = Database::memory_with_limits(schema, input(), limits).unwrap();
        assert_eq!(db.0.snapshot().budget.estimated_memory, exact);
        db.apply(db.view().revision(), vec![Edit::delete("items", "n2")])
            .unwrap();
        let after_one = exact - measured[1] - INDEX_ENTRY_MEMORY;
        assert_eq!(db.0.snapshot().budget.estimated_memory, after_one);
        db.apply(db.view().revision(), vec![Edit::delete("items", "n1")])
            .unwrap();
        let after_last = after_one - measured[0] - INDEX_ENTRY_MEMORY - index_key_cost(None);
        assert_eq!(db.0.snapshot().budget.estimated_memory, after_last);
        assert_eq!(
            db.view()
                .collection("items")
                .unwrap()
                .find()
                .where_null("group")
                .collect()
                .unwrap()
                .len(),
            0
        );
        db.apply(
            db.view().revision(),
            vec![Edit::update("items", "e1", json!({"group":null}))],
        )
        .unwrap();
        assert_eq!(db.0.snapshot().budget.estimated_memory, after_last);
        assert_eq!(
            db.view()
                .collection("items")
                .unwrap()
                .find()
                .where_null("group")
                .collect()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn large_reference_list_cost() {
        let row = json!({"id":"a","to":vec!["a";60000]});
        let cost = |item| {
            let schema = DbSchema::new(1)
                .add_model(
                    Model::closed("items")
                        .primary_key("id", Type::Text)
                        .required("to", Type::array(item)),
                )
                .build()
                .unwrap();
            let mut budget = Budget::default();
            budget.measure(&schema.models["items"], &row).unwrap();
            budget.estimated_memory
        };
        assert_eq!(
            cost(Type::reference("items")) - cost(Type::Text),
            60000 * 80
        );
    }
    #[test]
    fn null_reference_has_no_link_cost() {
        let schema = DbSchema::new(1)
            .add_model(
                Model::closed("items")
                    .primary_key("id", Type::Text)
                    .optional("parent", Type::reference("items")),
            )
            .build()
            .unwrap();
        let row = json!({"id":"a","parent":null});
        let mut cost = Budget::default();
        cost.measure(&schema.models["items"], &row).unwrap();
        assert_eq!(
            cost.estimated_memory,
            ROW_MEMORY
                + allocation(17)
                + SMALL_OBJECT_MEMORY
                + allocation(2)
                + allocation(6)
                + allocation(1)
        );
    }

    #[test]
    fn flat_million_fits_and_nested_boundary_refuses() {
        let flat = DbSchema::new(1)
            .add_model(
                Model::closed("items")
                    .primary_key("id", Type::Text)
                    .required("account", Type::Text)
                    .index("account")
                    .required("date", Type::Date)
                    .required("amount", Type::Decimal)
                    .required("category", Type::Text)
                    .required("note", Type::Text),
            )
            .build()
            .unwrap();
        let row = json!({"id":"00000000000000000000000000000000", "account":"a0000",
            "date":"2025-01-01", "amount":"12.50", "category":"groceries",
            "note":"monthly purchase"});
        let mut flat_cost = Budget::default();
        flat_cost.measure(&flat.models["items"], &row).unwrap();
        assert!(
            flat_cost.estimated_memory * 1_000_000
                + INDEX_ENTRY_MEMORY * 1_000_000
                + index_value_cost("a0000") * 1000
                <= MEMORY_CEILING
        );
        assert!(flat_cost.encoded * 1_000_000 <= DATABASE_BYTES);

        let mut item = Type::Integer;
        for _ in 0..5 {
            item = Type::closed_object().required("a", item);
        }
        let nested = DbSchema::new(1)
            .add_model(
                Model::closed("items")
                    .primary_key("id", Type::Text)
                    .required("values", Type::array(item)),
            )
            .build()
            .unwrap();
        let element = json!({"a":{"a":{"a":{"a":{"a":0}}}}});
        let row = json!({"id":"000000", "values": vec![element; 10_000]});
        let mut nested_cost = Budget::default();
        nested_cost.measure(&nested.models["items"], &row).unwrap();
        let admitted = MEMORY_CEILING / nested_cost.estimated_memory;
        let mut budget = Budget::default();
        for _ in 0..admitted {
            budget.add(nested_cost, 1_000_000, MEMORY_CEILING).unwrap();
        }
        assert!(matches!(
            budget.add(nested_cost, 1_000_000, MEMORY_CEILING),
            Err(LimitExceeded)
        ));
        assert_eq!(admitted, 41);
    }
}
