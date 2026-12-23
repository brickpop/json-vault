//! Exercise the writer's sizing pass without staging a full encrypted image.
use super::*;
use crate::{Document, Edit, Model, Type};
use serde_json::json;

fn load(rows: Vec<(&str, Document)>) -> Database {
    let model = |name| {
        Model::closed(name)
            .primary_key("id", Type::Text)
            .required("text", Type::Text)
    };
    let schema = DbSchema::new(1)
        .add_model(model("a"))
        .add_model(model("b"))
        .build()
        .unwrap();
    Database::memory_with_limits(schema, rows, Limits::default().max_rows(200_000)).unwrap()
}

fn sizes(db: &Database) -> Result<Vec<usize>> {
    trace::reset();
    let result = preflight(&db.view().0, |name, id| {
        matches!(name, "a" | "b") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    });
    assert_eq!((trace::seals(), trace::outputs()), (0, 0));
    result
}

#[test]
fn export_rows() {
    let rows = (0..100_000)
        .map(|i| {
            (
                if i < 50_000 { "a" } else { "b" },
                json!({"id":i.to_string(),"text":""}),
            )
        })
        .collect();
    let db = load(rows);
    assert_eq!(sizes(&db).unwrap().len(), 2);
    db.apply(
        db.view().revision(),
        vec![Edit::put("b", json!({"id":"extra","text":""}))],
    )
    .unwrap();
    assert_eq!(sizes(&db), Err(LimitExceeded));
}

#[test]
fn export_bytes() {
    let row = |id: &str, bytes: usize| {
        let mut doc = json!({"id":id,"text":""});
        doc["text"] = json!("x".repeat(bytes - serde_json::to_vec(&doc).unwrap().len()));
        doc
    };
    // 63 full lines and two half lines. Keep collection a unchanged.
    let mut rows: Vec<_> = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_"
        .chars()
        .map(|id| ("a", row(&id.to_string(), 786_343)))
        .collect();
    rows.extend([("b", row("x", 393_127)), ("b", row("y", 393_127))]);
    let db = load(rows);
    assert_eq!(sizes(&db).unwrap(), [63 * MIB, MIB]);
    // Same payload length, one extra byte in the public ID.
    db.apply(
        db.view().revision(),
        vec![Edit::delete("b", "y"), Edit::put("b", row("yy", 393_127))],
    )
    .unwrap();
    assert_eq!(line_len("yy", 393_127), Ok(MIB / 2 + 1));
    assert_eq!(sizes(&db), Err(LimitExceeded));
}
