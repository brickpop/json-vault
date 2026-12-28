use json_vault::{DbSchema, Edit, Model, ObjectFormat, Options, Type, Vault};
use serde_json::json;
use std::{error::Error, path::Path};

pub fn run(path: &Path) -> Result<(), Box<dyn Error>> {
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("books")
                .primary_key("id", Type::Text)
                .required("title", Type::Text)
                .index("title"),
        )
        .build()?;

    let vault = Vault::create(
        path,
        schema.clone(),
        Options::password("choose-a-password".into()),
        ObjectFormat::Sha256,
    )?;
    let db = vault.db();
    db.apply(
        db.view().revision(),
        vec![Edit::put("books", json!({"id": "b1", "title": "Dune"}))],
    )?;
    let book = db
        .collection("books")?
        .find()
        .where_eq("title", "Dune")
        .collect()?;
    assert_eq!(book.len(), 1);
    vault.save()?;
    drop(vault);

    let reopened = Vault::open(path, schema, Options::password("choose-a-password".into()))?;
    assert!(reopened.db().collection("books")?.get("b1")?.is_some());
    Ok(())
}

pub fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args().nth(1).expect("pass a new vault path");
    run(Path::new(&path))
}
