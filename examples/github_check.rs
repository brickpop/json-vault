//! A local backup test and an opt-in live GitHub check.
#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
use lsondb::{DbSchema, Edit, Model, ObjectFormat, Options, Remote, Type, Vault};
#[cfg(not(target_arch = "wasm32"))]
fn run(remote: &Remote) -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let schema = DbSchema::new(1)
        .add_model(Model::closed("notes").primary_key("id", Type::Text))
        .build()?;
    let v = Vault::create(
        &temp.path().join("source"),
        schema.clone(),
        Options::plain(),
        ObjectFormat::Sha256,
    )?;
    let note = serde_json::json!({"id":"example"});
    v.db().apply(
        v.db().view().revision(),
        vec![Edit::put("notes", note.clone())],
    )?;
    let head = v.save()?;
    assert_eq!(v.push(remote)?, head);
    let copy = Vault::download(remote, &temp.path().join("copy"), schema, Options::plain())?;
    assert_eq!(copy.head(), head);
    assert_eq!(
        copy.db().view().collection("notes")?.get("example")?,
        Some(note)
    );
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use zeroize::Zeroizing;
    let url = std::env::var("LSONDB_GITHUB_URL").map_err(|_| "Set LSONDB_GITHUB_URL")?;
    if !url.starts_with("https://github.com/") {
        return Err("Use an HTTPS repository URL on github.com".into());
    }
    let key = Zeroizing::new(
        std::env::var("LSONDB_GITHUB_TOKEN").map_err(|_| "Set LSONDB_GITHUB_TOKEN")?,
    );
    if key.is_empty() {
        return Err("Empty LSONDB_GITHUB_TOKEN".into());
    }
    let remote = Remote::new(&url, &key)?;
    drop(key);
    run(&remote)?;
    println!("GitHub push and download passed");
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "common/host.rs"]
mod host;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn example() {
    let host = host::Host::new("sha256");
    let remote = Remote::new(&host.url(), "fixture").unwrap();
    run(&remote).unwrap();
}
