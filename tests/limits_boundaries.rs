use json_vault::{Database, DbSchema, Document, Error, Limits, Model, Type};
use serde_json::json;

const MIB: usize = 1 << 20;

fn load(model: Model, input: Vec<Document>, policy: Option<Limits>) -> Result<Database, Error> {
    let schema = DbSchema::new(1).add_model(model).build()?;
    let rows = input.into_iter().map(|doc| ("items", doc)).collect();
    match policy {
        Some(limits) => Database::memory_with_limits(schema, rows, limits),
        None => Database::memory(schema, rows),
    }
}

fn items() -> Model {
    Model::closed("items").primary_key("id", Type::Text)
}

#[test]
fn custom_rows_preserve_document_and_candidate_checks() {
    let policy = || Some(Limits::default().max_rows(200_000));
    let oversized = json!({"id":"a","note":"x".repeat(MIB)});
    assert!(matches!(
        load(
            items().required("note", Type::Text),
            vec![oversized],
            policy()
        ),
        Err(Error::LimitExceeded)
    ));
}
