use json_vault::{Database, DbSchema, Document, Error, Model, Type};
use serde_json::json;

pub fn selection_db(documents: Vec<Document>) -> Result<Database, Error> {
    let model = Model::closed("items")
        .primary_key("id", Type::Text)
        .required("group", Type::Text)
        .required("code", Type::Text)
        .required("note", Type::Text)
        .index("group")
        .index("code");
    let schema = DbSchema::new(1).add_model(model).build()?;
    let input = documents.into_iter().map(|doc| ("items", doc)).collect();
    Database::memory(schema, input)
}

pub fn item(i: usize, group: &str) -> Document {
    let id = format!("{i:05}");
    json!({"id": id, "group": group, "code": id, "note": ""})
}

pub fn padded_rows(extra: usize) -> Vec<Document> {
    let mut input = vec![item(0, "other")];
    // Eight million bytes plus 388,608 bytes is exactly 8 MiB.
    for i in 1..=9 {
        let size = if i == 9 { 388_608 + extra } else { 1_000_000 };
        let mut row = item(i, "m");
        let padding = size - row.to_string().len();
        row["note"] = Document::String("x".repeat(padding));
        input.push(row);
    }
    input
}
