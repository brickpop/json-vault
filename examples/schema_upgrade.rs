#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
mod common;

#[cfg(not(target_arch = "wasm32"))]
use json_vault::{DbSchema, Edit, ObjectFormat, Options, Type, Vault};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Value, json};

#[cfg(not(target_arch = "wasm32"))]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("books.git");
    let v1 = common::books();
    let vault = Vault::create(&path, v1.clone(), Options::plain(), ObjectFormat::Sha256)?;
    vault.db().apply(
        vault.db().view().revision(),
        vec![Edit::put("books", json!({"id":"b1","title":"Dune"}))],
    )?;
    vault.save()?;
    drop(vault);
    let v2 = DbSchema::from(&v1)
        .version(2)
        .rename_field("books", "title", "name")
        .change_model("books", |m| {
            m.required("read", Type::Boolean)
                .optional("category", Type::Text)
        })
        .build()?;
    let upgraded = Vault::open(&path, v2.clone(), Options::plain())?;
    let row = upgraded
        .db()
        .view()
        .collection("books")?
        .get("b1")?
        .unwrap();
    assert_eq!(row["name"], "Dune");
    assert_eq!(row["read"], false);
    assert_eq!(row.get("category"), Some(&Value::Null));
    upgraded.save()?;
    drop(upgraded);
    let reopened = Vault::open(&path, v2, Options::plain())?;
    assert_eq!(
        reopened
            .db()
            .view()
            .collection("books")?
            .get("b1")?
            .unwrap()["name"],
        "Dune"
    );
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    run()
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn example() {
    run().unwrap();
}
