# Examples

Add `json-vault = { path = "../json-vault" }` and `serde_json = "1"` to your app's dependencies. On desktop, choose a new vault path inside a private directory.

## Create, edit, save and reopen

```rust,no_run
use json_vault::{DbSchema, Edit, Model, ObjectFormat, Options, Type, Vault};
use serde_json::json;
use std::{error::Error, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let path = Path::new("/path/to/private/books.git");
    let schema = DbSchema::new(1)
        .add_model(Model::closed("books")
            .primary_key("id", Type::Text)
            .required("title", Type::Text)
            .index("title"))
        .build()?;
    let vault = Vault::create(path, schema.clone(),
        Options::password("choose-a-password".into()), ObjectFormat::Sha256)?;
    let db = vault.db();
    db.apply(db.view().revision(),
        vec![Edit::put("books", json!({"id":"b1","title":"Untitled"}))])?;
    db.apply(db.view().revision(),
        vec![Edit::update("books", "b1", json!({"title":"Dune"}))])?;
    let books = db.view().collection("books")?.find().where_eq("title", "Dune").collect()?;
    assert_eq!(books.len(), 1);
    vault.save()?;
    drop(vault);

    let reopened = Vault::open(path, schema,
        Options::password("choose-a-password".into()))?;
    assert!(reopened.db().view().collection("books")?.get("b1")?.is_some());
    Ok(())
}
```

Replace the sample password before storing real data. The path must not already exist.

## Add a schema version

```rust
use json_vault::{DbSchema, Model, Type};

fn main() -> Result<(), json_vault::Error> {
    let v1 = DbSchema::new(1)
        .add_model(Model::closed("books")
            .primary_key("id", Type::Text)
            .required("title", Type::Text)
            .index("title"))
        .build()?;
    let v2 = DbSchema::from(&v1).version(2)
        .rename_field("books", "title", "name")
        .change_model("books", |m| m.required("read", Type::Boolean))
        .build()?;
    let _ = v2;
    Ok(())
}
```
