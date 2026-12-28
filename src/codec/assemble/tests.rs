//! Exercise the writer's sizing pass without staging a full encrypted image.
use super::*;
use crate::{Document, Model, Type};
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
    Database::memory_with_limits(schema, rows, Limits::default()).unwrap()
}

#[test]
fn export_rows() {
    // Load under a wider policy so admission cannot mask an export refusal.
    let sizes = |count| {
        let rows = (0..count)
            .map(|i| {
                (
                    if i < 5 { "a" } else { "b" },
                    json!({"id":i.to_string(),"text":""}),
                )
            })
            .collect();
        let db = load(rows);
        let mut state = (*db.view().0).clone();
        state.limits = Limits::default().max_rows(10);
        preflight(&state, None)
    };
    assert_eq!(sizes(10).unwrap().len(), 2);
    assert_eq!(sizes(11), Err(VaultError::Limits));
}

#[test]
fn export_bytes() {
    use std::sync::Arc;

    // Share one full-size row across equal-width keys for sizing only.
    // Materializing all documents would exceed the input byte budget.
    let row = |id: &str, bytes: usize| {
        let mut doc = json!({"id":id,"text":""});
        doc["text"] = json!("x".repeat(bytes - serde_json::to_vec(&doc).unwrap().len()));
        doc
    };
    let limit = stored_limit(598, true);
    let sizes = |id: &str| {
        let db = load(vec![("a", row("1000", 786_341)), ("b", row(id, 326_636))]);
        let mut state = (*db.view().0).clone();
        state.limits = Limits::default().max_rows(598);
        state.budget.rows = 598;
        let rows = Arc::make_mut(&mut state.tables.get_mut("a").unwrap().rows);
        let full = rows["1000"].clone();
        for key in 1001..1597 {
            rows.insert(key.to_string().into(), full.clone());
        }
        preflight(&state, None)
    };
    // 597 one-MiB lines, then a partial line in the second collection.
    assert_eq!(sizes("10000").unwrap(), [597 * MIB, limit - 597 * MIB]);
    // Same payload length, one extra byte in the public ID.
    assert_eq!(597 * MIB + line_len("100000", 326_636).unwrap(), limit + 1);
    assert_eq!(sizes("100000"), Err(VaultError::Limits));
}
