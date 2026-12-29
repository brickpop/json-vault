use json_vault::{Database, DbSchema, Edit, Model, Options, Type};
pub fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("notes")
                .primary_key("id", Type::Text)
                .optional("label", Type::Text),
        )
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("value", Type::Text),
        )
        .build()
        .unwrap()
}
pub fn options(encrypted: bool) -> Options {
    if encrypted {
        Options::password("test only".into())
    } else {
        Options::plain()
    }
}
pub fn put(db: &Database, id: &str) {
    let view = db.view();
    let note = serde_json::json!({"id":id,"label":null});
    let edits = vec![Edit::put("notes", note.clone())];
    let preview = view.with(edits.clone()).unwrap();
    assert_eq!(
        preview.collection("notes").unwrap().get(id).unwrap(),
        Some(note)
    );
    assert_eq!(db.view().revision(), view.revision());
    db.apply(view.revision(), edits).unwrap();
}
pub fn has(db: &Database, id: &str) -> bool {
    db.view().collection("notes").unwrap().get(id).unwrap()
        == Some(serde_json::json!({"id":id,"label":null}))
}
