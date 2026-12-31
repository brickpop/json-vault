#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
mod common;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "common/host.rs"]
mod host;

#[cfg(not(target_arch = "wasm32"))]
use lsondb::{Edit, ObjectFormat, Options, Remote, Vault};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;

#[cfg(not(target_arch = "wasm32"))]
fn run(url: &str, token: &str) -> Result<(), Box<dyn std::error::Error>> {
    let remote = Remote::new(url, token)?;
    let dir = tempfile::tempdir()?;
    let first = Vault::create(
        &dir.path().join("first"),
        common::books(),
        Options::password("example password".into()),
        ObjectFormat::Sha1,
    )?;
    first.db().apply(
        first.db().view().revision(),
        vec![Edit::put("books", json!({"id":"b1","title":"A"}))],
    )?;
    let saved = first.save()?;
    assert_eq!(first.push(&remote)?, saved);

    let second = Vault::download(
        &remote,
        &dir.path().join("second"),
        common::books(),
        Options::password("example password".into()),
    )?;
    second.db().apply(
        second.db().view().revision(),
        vec![Edit::put("books", json!({"id":"b2","title":"B"}))],
    )?;
    second.save()?;
    second.push(&remote)?;

    let incoming = first.fetch(&remote, &[])?.expect("second device saved");
    assert!(incoming.conflicts().is_empty());
    first.merge(&incoming, vec![])?;
    first.save()?;
    assert_eq!(first.push(&remote)?, first.head());
    if let Some(incoming) = second.fetch(&remote, &[])? {
        assert!(incoming.conflicts().is_empty());
        second.merge(&incoming, vec![])?;
        second.save()?;
    }
    let first = Vault::open(
        &dir.path().join("first"),
        common::books(),
        Options::password("example password".into()),
    )?;
    let second = Vault::open(
        &dir.path().join("second"),
        common::books(),
        Options::password("example password".into()),
    )?;
    assert_eq!(first.head(), second.head());
    let expected = vec![
        json!({"id":"b1","title":"A"}),
        json!({"id":"b2","title":"B"}),
    ];
    assert_eq!(
        first.db().view().collection("books")?.find().collect()?,
        expected
    );
    assert_eq!(
        second.db().view().collection("books")?.find().collect()?,
        expected
    );
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    run(
        &std::env::var("LSONDB_SYNC_URL")?,
        &std::env::var("LSONDB_SYNC_TOKEN")?,
    )
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn example() {
    let host = host::Host::new("sha1");
    run(&host.url(), "fixture").unwrap();
}
