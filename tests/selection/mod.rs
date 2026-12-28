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
