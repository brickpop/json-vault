#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
mod common;

#[cfg(not(target_arch = "wasm32"))]
use json_vault::{Edit, ObjectFormat, Options, Vault};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;

#[cfg(not(target_arch = "wasm32"))]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("books.git");
    let schema = common::books();
    let vault = Vault::create(
        &path,
        schema.clone(),
        Options::plain(),
        ObjectFormat::Sha256,
    )?;
    vault.db().apply(
        vault.db().view().revision(),
        vec![Edit::put("books", json!({"id":"b1","title":"Dune"}))],
    )?;
    vault.save()?;
    drop(vault);
    Vault::compact(&path)?; // At startup, compact before open only after every process closes its handles.
    let reopened = Vault::open(&path, schema, Options::plain())?;
    assert_eq!(
        reopened
            .db()
            .view()
            .collection("books")?
            .get("b1")?
            .unwrap()["title"],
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
